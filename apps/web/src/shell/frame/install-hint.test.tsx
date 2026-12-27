import { act, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { HINT_KEY, InstallHint, useInstallHint } from './InstallHint';

function Harness() {
  const state = useInstallHint();
  return <InstallHint state={state} />;
}

const originalMatchMedia = window.matchMedia.bind(window);
const hint = () => screen.queryByRole('region', { name: 'Install Wrapt' });

beforeEach(() => {
  localStorage.clear();
});
afterEach(() => {
  window.matchMedia = originalMatchMedia;
  delete (navigator as { standalone?: boolean }).standalone;
  vi.restoreAllMocks();
});

describe('the install hint @SHL-FR-01', () => {
  it('shows the iOS wording when not installed and not dismissed', () => {
    render(<Harness />);
    expect(hint()).toHaveTextContent('tap Share, then Add to Home Screen');
  });

  it('remembers a dismissal', async () => {
    const view = render(<Harness />);
    await userEvent.click(screen.getByRole('button', { name: 'Dismiss' }));
    expect(hint()).toBeNull();
    expect(localStorage.getItem(HINT_KEY)).toBe('1');
    view.unmount();
    render(<Harness />);
    expect(hint()).toBeNull();
  });

  it('is hidden in display-mode standalone', () => {
    window.matchMedia = (query: string) =>
      ({
        matches: query === '(display-mode: standalone)',
        media: query,
        addEventListener: () => undefined,
        removeEventListener: () => undefined,
      }) as unknown as MediaQueryList;
    render(<Harness />);
    expect(hint()).toBeNull();
  });

  it('is hidden when iOS reports navigator.standalone', () => {
    Object.defineProperty(navigator, 'standalone', { value: true, configurable: true });
    render(<Harness />);
    expect(hint()).toBeNull();
  });

  it('calls the captured install prompt on Android', async () => {
    render(<Harness />);
    const prompt = vi.fn(() => Promise.resolve());
    const event = Object.assign(new Event('beforeinstallprompt', { cancelable: true }), {
      prompt,
    });
    act(() => {
      window.dispatchEvent(event);
    });
    expect(event.defaultPrevented).toBe(true);
    await userEvent.click(await screen.findByRole('button', { name: 'Install' }));
    expect(prompt).toHaveBeenCalledTimes(1);
  });

  it('renders when localStorage throws', async () => {
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new Error('blocked');
    });
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('blocked');
    });
    render(<Harness />);
    expect(hint()).not.toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Dismiss' }));
    expect(hint()).toBeNull();
  });
});
