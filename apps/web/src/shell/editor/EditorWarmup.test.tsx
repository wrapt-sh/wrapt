import type { EditorHostServices, RichTextEditorProps } from '@wrapt/editor';
import { act, cleanup, render, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { EditorWarmup } from './EditorWarmup';

const { mounted } = vi.hoisted(() => ({ mounted: vi.fn() }));
vi.mock('@wrapt/editor', () => ({
  RichTextEditor: (props: RichTextEditorProps) => (
    <div
      ref={(node) => {
        if (node) mounted(props, node.parentElement);
      }}
    />
  ),
}));
const services: EditorHostServices = {
  searchRefs: () => Promise.resolve([]),
  searchPeople: () => Promise.resolve([]),
  renderChip: () => null,
  openRef: () => undefined,
};
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

describe('shared idle editor warm-up', () => {
  it.each(['comment', 'description'] as const)(
    'warms %s once at idle, hidden, inert and read-only, then removes it',
    async (preset) => {
      let idle: IdleRequestCallback | undefined;
      const cancel = vi.fn();
      const requestIdle = vi.fn((callback: IdleRequestCallback) => {
        idle = callback;
        return 17;
      });
      vi.stubGlobal('requestIdleCallback', requestIdle);
      vi.stubGlobal('cancelIdleCallback', cancel);
      const view = render(<EditorWarmup preset={preset} services={services} />);
      await waitFor(() => {
        expect(requestIdle).toHaveBeenCalledOnce();
      });
      expect(mounted).not.toHaveBeenCalled();
      act(() => {
        idle?.({ didTimeout: false, timeRemaining: () => 50 });
      });
      expect(mounted).toHaveBeenCalledOnce();
      const [props, parent] = mounted.mock.calls[0] as [RichTextEditorProps, HTMLElement];
      expect(props).toMatchObject({ preset, readOnly: true, value: '', services });
      expect(props.autoFocus).not.toBe(true);
      expect(parent).toHaveAttribute('hidden');
      expect(parent).toHaveAttribute('inert');
      expect(parent).toHaveAttribute('aria-hidden', 'true');
      expect(view.container).toBeEmptyDOMElement();
      view.rerender(<EditorWarmup preset={preset} services={{ ...services }} />);
      expect(requestIdle).toHaveBeenCalledOnce();
      expect(mounted).toHaveBeenCalledOnce();
    },
  );

  it('falls back to two seconds and cancels the timer on unmount', async () => {
    vi.stubGlobal('requestIdleCallback', undefined);
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    const view = render(<EditorWarmup preset="comment" services={services} />);
    await act(() => vi.advanceTimersByTimeAsync(1999));
    expect(mounted).not.toHaveBeenCalled();
    view.unmount();
    await act(() => vi.advanceTimersByTimeAsync(1));
    expect(mounted).not.toHaveBeenCalled();
    render(<EditorWarmup preset="comment" services={services} />);
    await act(() => vi.advanceTimersByTimeAsync(2000));
    expect(mounted).toHaveBeenCalledOnce();
  });

  it('cancels the idle callback when the stream unmounts first', () => {
    const cancel = vi.fn();
    vi.stubGlobal('requestIdleCallback', () => 23);
    vi.stubGlobal('cancelIdleCallback', cancel);
    render(<EditorWarmup preset="comment" services={services} />).unmount();
    expect(cancel).toHaveBeenCalledWith(23);
    expect(mounted).not.toHaveBeenCalled();
  });
});
