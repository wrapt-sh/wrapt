import {
  createMemoryHistory,
  createRootRoute,
  createRouter,
  RouterProvider,
} from '@tanstack/react-router';
import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useState } from 'react';
import { describe, expect, it } from 'vitest';
import { searchTerms } from '../format';
import { TranscriptTab } from './TranscriptTab';
import { holdsTerms, type TranscriptView } from '../hooks/useTranscriptView';
import type { Recording } from '../hooks/useRecording';
import type { MeetingWrites } from '../hooks/useMeetingWrites';
import type { MeetingDetail, Segment } from '../types';

/*
 * A long transcript in real Chromium (ADR-0020: lists over 200 rows are virtualised), in the
 * hierarchy of the meeting detail pane: a `data-page-scroll` scroller with content above the list.
 * Only a window of lines is in the DOM; `?t=`, follow-along and find still reach any line.
 * Fictional data only.
 */

const PANE = 500;

const pad = (n: number) => String(n).padStart(4, '0');
const PELICANS = [300, 600, 900];
const WALRUSES = [700];
const FIRST_PAGE = 500;

function lines(count: number): Segment[] {
  return Array.from({ length: count }, (_, i) => ({
    seq: i + 1,
    start_ms: i * 1000,
    end_ms: i * 1000 + 900,
    speaker: 'Ana Example',
    speaker_id: 'sp-1',
    text: `Line ${pad(i)}${PELICANS.includes(i) ? ' about a pelican' : ''}${WALRUSES.includes(i) ? ' with a walrus' : ''}`,
  })) as unknown as Segment[];
}

const meeting = {
  key: 'M-900',
  captures: [],
  people: [],
  capabilities: { owner: true },
} as unknown as MeetingDetail;
const writes = {
  pending: false,
  renameSpeaker: () => Promise.resolve('ok'),
} as unknown as MeetingWrites;
const speakers = [
  {
    id: 'sp-1',
    label: 'Speaker 1',
    display_name: 'Ana Example',
    renamable: true,
    participant_id: null,
  },
];

/** A player stub: the clock is the transcript's (playback ms = transcript ms). */
function player() {
  const listeners = new Set<() => void>();
  const state = { time: 0, playing: false };
  const recording = {
    controller: {
      subscribe: (listener: () => void) => {
        listeners.add(listener);
        return () => {
          listeners.delete(listener);
        };
      },
      getState: () => state,
    },
    clock: { parts: [{ id: 'p', startedMs: 0, durationMs: 5_000_000, offsetMs: 0 }], anchorMs: 0 },
    playFrom: () => undefined,
  } as unknown as Recording;
  return {
    recording,
    setTime: (seconds: number) => {
      state.time = seconds;
      state.playing = true;
      act(() => {
        listeners.forEach((listener) => {
          listener();
        });
      });
    },
  };
}

function Pane({
  count,
  t,
  recording,
  phone = false,
  paged = false,
}: {
  count: number;
  t?: number;
  recording?: Recording;
  /** The pane grows with its content and `main#main` scrolls (phone, below 861 px). */
  phone?: boolean;
  /** Only the first page of lines is loaded until "Load more" is pressed. */
  paged?: boolean;
}) {
  const [find, setFind] = useState('');
  const [all] = useState(() => lines(count));
  const [loaded, setLoaded] = useState(paged ? FIRST_PAGE : count);
  const segments = all.slice(0, loaded);
  const terms = searchTerms(find);
  const view = {
    segments,
    speakers,
    captureId: undefined,
    loading: false,
    failed: false,
    partial: false,
    retry: () => undefined,
    capture: undefined,
    speaker: undefined,
    setSpeaker: () => undefined,
    find,
    setFind,
    terms,
    matches: segments.filter((s) => holdsTerms(s.text, terms)).length,
  } as unknown as TranscriptView;
  const detail = (
    <div
      data-testid="pane"
      data-page-scroll
      style={phone ? { overflowY: 'auto' } : { height: PANE, overflowY: 'auto' }}
    >
      <div style={{ height: 300 }}>Header and tabs</div>
      <TranscriptTab
        meeting={meeting}
        view={view}
        writes={writes}
        search={t === undefined ? {} : { t }}
        recording={recording}
      />
    </div>
  );
  return (
    <>
      {paged && (
        <button
          type="button"
          onClick={() => {
            setLoaded(count);
          }}
        >
          Load more
        </button>
      )}
      {phone ? (
        <main id="main" data-testid="main" style={{ height: PANE, overflowY: 'auto' }}>
          {detail}
        </main>
      ) : (
        detail
      )}
    </>
  );
}

function mount(props: Parameters<typeof Pane>[0]) {
  const root = createRootRoute({ component: () => <Pane {...props} /> });
  const router = createRouter({
    routeTree: root,
    history: createMemoryHistory({ initialEntries: ['/'] }),
  });
  return render(<RouterProvider router={router} />);
}

const pane = () => screen.getByTestId('pane');
const items = () =>
  within(screen.getByRole('list', { name: 'Transcript' })).queryAllByRole('listitem');
const row = (n: number) =>
  screen.queryByText(`Line ${pad(n)}`, { exact: false })?.closest('li') ?? null;

function inView(element: HTMLElement | null): boolean {
  if (!element) return false;
  const box = pane().getBoundingClientRect();
  const rect = element.getBoundingClientRect();
  return rect.top >= box.top - 1 && rect.bottom <= box.bottom + 1;
}
const shown = (n: number) => () => {
  expect(inView(row(n))).toBe(true);
};

describe('a long transcript', () => {
  it('mounts a window of 1,000 lines, not all of them', async () => {
    mount({ count: 1000 });
    await screen.findByRole('list', { name: 'Transcript' });
    await waitFor(() => {
      expect(items().length).toBeGreaterThan(0);
    });
    expect(items().length).toBeLessThan(200);
    expect(items()[0]).toHaveAttribute('aria-setsize', '1000');
  });

  it('keeps every line of a short transcript', async () => {
    mount({ count: 150 });
    await screen.findByRole('list', { name: 'Transcript' });
    expect(items()).toHaveLength(150);
  });

  it('opens a ?t= link to a line that is not rendered, marks it and scrolls to it', async () => {
    mount({ count: 1000, t: 700 });
    await waitFor(() => {
      expect(row(700)).toHaveAttribute('data-now');
    });
    await waitFor(shown(700));
    expect(items().length).toBeLessThan(200);
  });

  it('follows playback to a line that is not rendered, but not within 5 s of a scroll', async () => {
    const clock = player();
    mount({ count: 1000, recording: clock.recording });
    await screen.findByRole('list', { name: 'Transcript' });
    clock.setTime(10);
    await waitFor(() => {
      expect(row(10)).toHaveAttribute('data-now');
    });
    clock.setTime(800);
    await waitFor(() => {
      expect(row(800)).toHaveAttribute('data-now');
    });
    await waitFor(shown(800));
    // The reader scrolls: the next line does not pull the page.
    act(() => {
      document.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: 120 }));
    });
    clock.setTime(100);
    await waitFor(() => {
      expect(row(100)).toHaveAttribute('data-now');
    });
    // Measuring lines above the view may shift the scroll a little; the page is not taken to line 100.
    expect(inView(row(100))).toBe(false);
  });

  it('scrolls to the first match of a term that only an unrendered line holds', async () => {
    mount({ count: 1000 });
    await screen.findByRole('list', { name: 'Transcript' });
    const user = userEvent.setup();
    await user.click(screen.getByRole('searchbox', { name: 'Find in transcript' }));
    await user.paste('pelican');
    await waitFor(shown(300));
    expect(row(300)).toHaveAttribute('data-match');
  });

  it('moves to the next match on Enter and the previous on Shift+Enter', async () => {
    mount({ count: 1000 });
    await screen.findByRole('list', { name: 'Transcript' });
    const user = userEvent.setup();
    await user.click(screen.getByRole('searchbox', { name: 'Find in transcript' }));
    await user.paste('pelican');
    await waitFor(shown(300));
    await user.keyboard('{Enter}');
    await waitFor(shown(600));
    await user.keyboard('{Enter}');
    await waitFor(shown(900));
    await user.keyboard('{Shift>}{Enter}{/Shift}');
    await waitFor(shown(600));
  });

  it('keeps the line whose speaker is being renamed mounted after scrolling away', async () => {
    mount({ count: 1000 });
    await screen.findByRole('list', { name: 'Transcript' });
    const user = userEvent.setup();
    await user.click(
      screen.getAllByRole('button', { name: 'Rename Ana Example' })[0] as HTMLElement,
    );
    await screen.findByRole('textbox', { name: 'Name of Ana Example' });
    pane().scrollTop = pane().scrollHeight;
    await waitFor(() => {
      expect(row(990)).not.toBeNull();
    });
    expect(row(200)).toBeNull();
    expect(screen.getByRole('textbox', { name: 'Name of Ana Example' })).toBeInTheDocument();
    expect(items().length).toBeLessThan(200);
  });
});

describe('a long transcript on a phone (the pane grows, main#main scrolls)', () => {
  const main = () => screen.getByTestId('main');
  const inMain = (element: HTMLElement | null): boolean => {
    if (!element) return false;
    const box = main().getBoundingClientRect();
    const rect = element.getBoundingClientRect();
    return rect.top >= box.top - 1 && rect.bottom <= box.bottom + 1;
  };

  it('mounts a window, not all 1,000 lines, and ?t= scrolls main#main', async () => {
    mount({ count: 1000, t: 700, phone: true });
    await waitFor(() => {
      expect(row(700)).toHaveAttribute('data-now');
    });
    await waitFor(() => {
      expect(inMain(row(700))).toBe(true);
    });
    expect(items().length).toBeLessThan(200);
    expect(main().scrollTop).toBeGreaterThan(0);
    expect(pane().scrollTop).toBe(0);
  });
});

describe('a transcript that loads in pages', () => {
  it('scrolls to the first match when the page holding it arrives, without Enter', async () => {
    mount({ count: 1000, paged: true });
    await screen.findByRole('list', { name: 'Transcript' });
    const user = userEvent.setup();
    await user.click(screen.getByRole('searchbox', { name: 'Find in transcript' }));
    await user.paste('walrus');
    expect(row(700)).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Load more' }));
    await waitFor(shown(700));
    expect(row(700)).toHaveAttribute('data-match');
  });
});
