import { act, render } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { notify, takeNotifications } from './notify';
import { ToastBridge } from './ToastBridge';

const toast = vi.hoisted(() => ({
  add: vi.fn(),
  close: vi.fn(),
}));
vi.mock('@wrapt/ui', () => ({
  useToast: () => toast,
  Toaster: () => null,
}));
afterEach(() => {
  takeNotifications();
  vi.resetAllMocks();
});

describe('ToastBridge keyed notifications', () => {
  it('closes the last toast with the same key before adding its replacement and strips the key', () => {
    toast.add
      .mockReturnValueOnce({ ok: true, id: 'first' })
      .mockReturnValueOnce({ ok: true, id: 'unkeyed' })
      .mockReturnValueOnce({ ok: true, id: 'second' })
      .mockReturnValueOnce({ ok: true, id: 'third' });
    notify({ key: 'inbox.undo', title: 'Done' });
    const view = render(<ToastBridge />);
    act(() => {
      notify({ title: 'Unrelated' });
    });
    view.rerender(<ToastBridge />);
    act(() => {
      notify({ key: 'inbox.undo', title: 'Marked 2 done' });
      notify({ key: 'inbox.undo', title: 'Snoozed' });
    });
    expect(toast.add.mock.calls).toEqual([
      [{ title: 'Done' }],
      [{ title: 'Unrelated' }],
      [{ title: 'Marked 2 done' }],
      [{ title: 'Snoozed' }],
    ]);
    expect(toast.close.mock.calls).toEqual([['first'], ['second']]);
    expect(toast.close.mock.invocationCallOrder[0]).toBeLessThan(
      required(toast.add.mock.invocationCallOrder[2]),
    );
    expect(toast.close.mock.invocationCallOrder[1]).toBeLessThan(
      required(toast.add.mock.invocationCallOrder[3]),
    );
  });

  it('drains queued keyed toasts in order and keeps independent keys independent', () => {
    toast.add
      .mockReturnValueOnce({ ok: true, id: 'inbox' })
      .mockReturnValueOnce({ ok: true, id: 'save' })
      .mockReturnValueOnce({ ok: true, id: 'new-inbox' });
    notify({ key: 'inbox.undo', title: 'Done' });
    notify({ key: 'save', title: 'Saved' });
    notify({ key: 'inbox.undo', title: 'Marked 2 done' });
    render(<ToastBridge />);
    expect(toast.close.mock.calls).toEqual([['inbox']]);
    expect(toast.add).toHaveBeenCalledTimes(3);
    expect(takeNotifications()).toEqual([]);
  });

  it('runs an action once and closes its toast', () => {
    toast.add.mockReturnValueOnce({ ok: true, id: 'undo-toast' });
    const onClick = vi.fn();
    render(<ToastBridge />);
    act(() => {
      notify({ key: 'inbox.undo', title: 'Done', action: { label: 'Undo', onClick } });
    });
    const shown = required(
      toast.add.mock.calls[0]?.[0] as Parameters<typeof notify>[0] | undefined,
    );
    expect(shown.action?.label).toBe('Undo');
    shown.action?.onClick();
    expect(onClick).toHaveBeenCalledTimes(1);
    expect(toast.close).toHaveBeenCalledWith('undo-toast');
  });

  it('does not retain an id when adding a keyed toast was rate limited', () => {
    toast.add
      .mockReturnValueOnce({ ok: false, reason: 'rate-limited' })
      .mockReturnValueOnce({ ok: true, id: 'shown' });
    render(<ToastBridge />);
    act(() => {
      notify({ key: 'background', title: 'Background', unsolicited: true });
      notify({ key: 'background', title: 'Later', unsolicited: true });
    });
    expect(toast.close).not.toHaveBeenCalled();
    expect(toast.add).toHaveBeenLastCalledWith({ title: 'Later', unsolicited: true });
  });
});

function required<T>(value: T | undefined): T {
  if (value === undefined) throw new Error('Missing call');
  return value;
}
