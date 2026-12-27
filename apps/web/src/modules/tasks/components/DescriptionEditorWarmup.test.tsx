import type { EditorHostServices, RichTextEditorProps } from '@wrapt/editor';
import { act, cleanup, render, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { DescriptionEditorWarmup } from './DescriptionEditorWarmup';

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
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

describe('Tasks description editor warm-up', () => {
  it('warms the description preset once through the SDK at idle, hidden, inert and read-only', async () => {
    let idle: IdleRequestCallback | undefined;
    const requestIdle = vi.fn((callback: IdleRequestCallback) => {
      idle = callback;
      return 17;
    });
    vi.stubGlobal('requestIdleCallback', requestIdle);
    vi.stubGlobal('cancelIdleCallback', vi.fn());
    const view = render(<DescriptionEditorWarmup services={services} />);
    // The SDK exposes the shared warm-up lazily.
    await waitFor(() => {
      expect(requestIdle).toHaveBeenCalledOnce();
    });
    expect(mounted).not.toHaveBeenCalled();
    act(() => {
      idle?.({ didTimeout: false, timeRemaining: () => 50 });
    });
    expect(mounted).toHaveBeenCalledOnce();
    const [props, parent] = mounted.mock.calls[0] as [RichTextEditorProps, HTMLElement];
    expect(props).toMatchObject({ preset: 'description', readOnly: true, value: '', services });
    expect(props.autoFocus).not.toBe(true);
    expect(parent).toHaveAttribute('hidden');
    expect(parent).toHaveAttribute('inert');
    expect(parent).toHaveAttribute('aria-hidden', 'true');
    expect(view.container).toBeEmptyDOMElement();
    view.rerender(<DescriptionEditorWarmup services={{ ...services }} />);
    expect(requestIdle).toHaveBeenCalledOnce();
    expect(mounted).toHaveBeenCalledOnce();
  });
});
