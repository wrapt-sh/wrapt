import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { closeComments, commentsOpen, openComments } from '../../canvas/comments/panel-state';
import { CommentsPanel } from '../../canvas/comments/CommentsList';
import {
  COMMENTS_PANEL_WIDTH,
  sidePanelInset,
  VERSIONS_PANEL_WIDTH,
} from '../../canvas/side-panel';
import { fakeUi, makeBoardStore } from '../../canvas/test-support';
import { closeVersions, openVersions, versionsOpen } from '../../versions/panel-state';
import { Minimap } from './Minimap';
import { VersionsPanel } from './VersionsPanel';

beforeEach(() => {
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(() => null);
});
afterEach(() => {
  closeComments();
  closeVersions();
  sidePanelInset.set(0);
  vi.restoreAllMocks();
});

const editor = { boardKey: 'B-1', role: 'editor' };

vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  useCommentThreads: () => ({ threads: [], loading: false, error: null }),
}));

const rightOf = (el: HTMLElement): string => el.style.right;

describe('the minimap beside an open side panel', () => {
  it('sits at the corner when no panel is open', () => {
    render(<Minimap ui={fakeUi(makeBoardStore([]))} />);
    expect(rightOf(screen.getByRole('group', { name: 'Minimap' }))).toBe('');
  });

  it('moves left of the version history panel by its width', () => {
    const ui = fakeUi(makeBoardStore([]));
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      <QueryClientProvider client={client}>
        <VersionsPanel {...editor} />
        <Minimap ui={ui} />
      </QueryClientProvider>,
    );
    act(() => {
      openVersions();
    });
    expect(versionsOpen.get()).toBe(true);
    expect(rightOf(screen.getByRole('group', { name: 'Minimap' }))).toContain(
      `${String(VERSIONS_PANEL_WIDTH)}px`,
    );
    act(() => {
      closeVersions();
    });
    expect(rightOf(screen.getByRole('group', { name: 'Minimap' }))).toBe('');
  });

  it('moves left of the comments panel by its width', () => {
    const ui = fakeUi(makeBoardStore([]));
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      <QueryClientProvider client={client}>
        <CommentsPanel ui={ui} boardKey="B-1" boardRole="editor" />
        <Minimap ui={ui} />
      </QueryClientProvider>,
    );
    act(() => {
      openComments();
    });
    expect(commentsOpen.get()).toBe(true);
    expect(rightOf(screen.getByRole('group', { name: 'Minimap' }))).toContain(
      `${String(COMMENTS_PANEL_WIDTH)}px`,
    );
  });

  it('keeps the open panel width when one panel replaces the other', () => {
    const ui = fakeUi(makeBoardStore([]));
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      <QueryClientProvider client={client}>
        <VersionsPanel {...editor} />
        <CommentsPanel ui={ui} boardKey="B-1" boardRole="editor" />
        <Minimap ui={ui} />
      </QueryClientProvider>,
    );
    act(() => {
      openComments();
    });
    expect(sidePanelInset.get()).toBe(COMMENTS_PANEL_WIDTH);
    act(() => {
      openVersions();
    });
    expect(sidePanelInset.get()).toBe(VERSIONS_PANEL_WIDTH);
    act(() => {
      openComments();
    });
    expect(sidePanelInset.get()).toBe(COMMENTS_PANEL_WIDTH);
  });
});
