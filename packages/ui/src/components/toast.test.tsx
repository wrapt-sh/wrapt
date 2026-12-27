import { act, render, screen } from '@testing-library/react';
import { useEffect } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Toaster, useToast, type AddToastResult } from './toast';

type ToastApi = ReturnType<typeof useToast>;
const api: { current: ToastApi | null } = { current: null };

function Capture() {
  const toast = useToast();
  useEffect(() => {
    api.current = toast;
  });
  return null;
}

function add(input: Parameters<ToastApi['add']>[0]): AddToastResult {
  let result: AddToastResult | undefined;
  act(() => {
    result = api.current?.add(input);
  });
  if (result === undefined) throw new Error('add did not run');
  return result;
}

describe('Toast rate limit (at most one unsolicited toast per 10 s)', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    render(
      <Toaster timeout={0}>
        <Capture />
      </Toaster>,
    );
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it('shows the first unsolicited toast', () => {
    const result = add({ title: 'First', unsolicited: true });
    expect(result.ok).toBe(true);
    expect(screen.getByText('First')).toBeInTheDocument();
  });

  it('refuses a second unsolicited toast within 10 s and does not show it', () => {
    add({ title: 'First', unsolicited: true });
    act(() => {
      vi.advanceTimersByTime(9_999);
    });
    const second = add({ title: 'Second', unsolicited: true });
    expect(second).toEqual({ ok: false, reason: 'rate-limited' });
    expect(screen.queryByText('Second')).toBeNull();
    expect(screen.getByText('First')).toBeInTheDocument();
  });

  it('shows an unsolicited toast again once 10 s have passed', () => {
    add({ title: 'First', unsolicited: true });
    act(() => {
      vi.advanceTimersByTime(10_000);
    });
    const third = add({ title: 'Third', unsolicited: true });
    expect(third.ok).toBe(true);
    expect(screen.getByText('Third')).toBeInTheDocument();
  });

  it('never limits a response toast, and it does not start the window', () => {
    expect(add({ title: 'Saved A' }).ok).toBe(true);
    expect(add({ title: 'Saved B' }).ok).toBe(true);
    expect(add({ title: 'Unsolicited', unsolicited: true }).ok).toBe(true);
    expect(add({ title: 'Saved C' }).ok).toBe(true);
    expect(screen.getByText('Saved C')).toBeInTheDocument();
  });

  it('does not restart the window for a refused toast', () => {
    add({ title: 'First', unsolicited: true });
    act(() => {
      vi.advanceTimersByTime(6_000);
    });
    expect(add({ title: 'Refused', unsolicited: true }).ok).toBe(false);
    act(() => {
      vi.advanceTimersByTime(4_000);
    });
    expect(add({ title: 'Allowed', unsolicited: true }).ok).toBe(true);
  });

  it('returns an id for shown toasts', () => {
    const result = add({ title: 'With id' });
    expect(result.ok && typeof result.id).toBe('string');
  });
});

describe('Toast markup', () => {
  it('renders the title as plain text, not a heading (toasts must not add headings to the page)', () => {
    render(
      <Toaster timeout={0}>
        <Capture />
      </Toaster>,
    );
    add({ title: 'Saved', description: 'All changes stored' });
    expect(screen.getByText('Saved')).toBeInTheDocument();
    expect(screen.queryAllByRole('heading')).toEqual([]);
  });
});
