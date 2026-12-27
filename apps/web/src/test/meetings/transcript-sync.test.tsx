import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { mockMeetings } from '@/mocks/meetings';
import { open, setupMeetingsWorld } from './harness';
import { installFakeMedia, type FakeMedia } from './fake-media';

/* Transcript sync and timestamp links (CC3b S2; MTG-FR-23, -53, -60). */
vi.mock('@wrapt/media/player', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@wrapt/media/player')>()),
  createSourceAdapter: () => ({ attach: () => Promise.resolve(), detach: () => undefined }),
}));

setupMeetingsWorld();

let media: FakeMedia;
beforeEach(() => {
  media = installFakeMedia(2280);
});
afterEach(() => {
  media.restore();
  vi.restoreAllMocks();
});

const tab = async (name: string) =>
  within(await screen.findByRole('tablist', { name: 'Meeting' })).getByRole('tab', { name });
const rows = async () =>
  within(await screen.findByRole('tabpanel', { name: /^Transcript/ })).findAllByRole('listitem');
const video = (): HTMLVideoElement => {
  const el = document.querySelector('video');
  if (!el) throw new Error('no video');
  return el;
};
const play = async (seconds: number) => {
  await waitFor(() => {
    expect(document.querySelector('video')).not.toBeNull();
  });
  act(() => {
    media.setTime(video(), seconds);
  });
};

describe('the transcript follows the recording', () => {
  it('highlights the line being played and moves the mark with the clock', async () => {
    const user = userEvent.setup();
    await open('/meetings/M-40?tab=recording');
    await play(100);
    await user.click(await tab('Transcript'));
    let list = await rows();
    expect(list.filter((r) => r.hasAttribute('data-now'))).toHaveLength(1);
    expect(list.find((r) => r.hasAttribute('data-now'))).toHaveTextContent('01:35');
    act(() => {
      media.setTime(video(), 1310);
    });
    list = await rows();
    await waitFor(() => {
      expect(list.find((r) => r.hasAttribute('data-now'))).toHaveTextContent('21:40');
    });
  });

  it('scrolls to the current line, but leaves the person alone for 5 s after they scroll', async () => {
    vi.useFakeTimers({ toFake: ['Date'] });
    const scroll = vi.fn();
    Element.prototype.scrollIntoView = scroll;
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime.bind(vi) });
    await open('/meetings/M-40?tab=recording');
    await play(30);
    await user.click(await tab('Transcript'));
    await rows();
    await waitFor(() => {
      expect(scroll).toHaveBeenCalled();
    });
    scroll.mockClear();
    // The person scrolls: the next line does not pull the page.
    act(() => {
      document.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: 120 }));
    });
    act(() => {
      media.setTime(video(), 100);
    });
    await waitFor(async () => {
      expect((await rows()).find((r) => r.hasAttribute('data-now'))).toHaveTextContent('01:35');
    });
    expect(scroll).not.toHaveBeenCalled();
    // Five seconds later the follow-along resumes.
    vi.setSystemTime(Date.now() + 5_100);
    act(() => {
      media.setTime(video(), 145);
    });
    await waitFor(() => {
      expect(scroll).toHaveBeenCalledWith({ block: 'center' });
    });
  });

  it('plays from a line when its time is clicked, in the Recording tab', async () => {
    const user = userEvent.setup();
    await open('/meetings/M-40?tab=transcript');
    const list = await rows();
    expect(within(list[2] as HTMLElement).getByRole('button', { name: '01:35' })).toHaveAttribute(
      'title',
      'Play from here',
    );
    await user.click(within(list[2] as HTMLElement).getByRole('button', { name: '01:35' }));
    expect(await tab('Recording')).toHaveAttribute('aria-selected', 'true');
    await waitFor(() => {
      expect(video().paused).toBe(false);
    });
    expect(await screen.findByText('01:35 / 38:00')).toBeVisible();
  });

  it('keeps the old behaviour without a recording: a time highlights its line', async () => {
    const user = userEvent.setup();
    const { router } = await open('/meetings/M-41?tab=transcript');
    const list = await rows();
    await user.click(within(list[1] as HTMLElement).getAllByRole('button')[0] as HTMLElement);
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ tab: 'transcript', t: 31 });
    });
  });
});

describe('links to a moment', () => {
  it('copies M-40@01:40 from the player at the current time', async () => {
    const user = userEvent.setup();
    await open('/meetings/M-40?tab=recording');
    await play(100);
    await user.click(await screen.findByRole('button', { name: 'Copy link at current time' }));
    expect(await navigator.clipboard.readText()).toBe('M-40@01:40');
  });

  it('copies the moment of a transcript line', async () => {
    const user = userEvent.setup();
    await open('/meetings/M-40?tab=transcript');
    const list = await rows();
    await user.click(
      within(list[3] as HTMLElement).getByRole('button', { name: 'Copy link to this moment' }),
    );
    expect(await navigator.clipboard.readText()).toBe('M-40@02:20');
  });

  it('opens /meetings/M-40?t=100 from the ref M-40@01:40', async () => {
    const { router } = await open('/r/M-40@01:40');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/meetings/M-40');
    });
    expect(router.state.location.search).toMatchObject({ t: 100 });
  });
});

describe('an alternate capture has a clock of its own', () => {
  /** M-40 gets a second note whose lines are counted from its own start, five minutes later. */
  function withSecondNote(): string {
    const record = mockMeetings.records.get('M-40');
    const donor = mockMeetings.records.get('M-41')?.captures.find((c) => !c.view.primary);
    const primary = record?.captures.find((c) => c.view.primary);
    if (!record || !donor || !primary) throw new Error('fixture');
    const id = '0198f1c0-6100-7000-8000-0000000040b1';
    const view = { ...donor.view, id, created_at: primary.view.created_at ?? null };
    record.captures.push({
      view,
      transcript: { ...donor.transcript, captureId: id },
    });
    record.detail.captures = [...record.detail.captures, view];
    return id;
  }

  it('does not seek the primary clock, highlight by it, or copy its time for the other note', async () => {
    const user = userEvent.setup();
    const id = withSecondNote();
    const { router } = await open(`/meetings/M-40?tab=transcript&capture=${id}`);
    const list = await rows();
    const line = list[1] as HTMLElement;
    await user.click(within(line).getByRole('button', { name: 'Copy link to this moment' }));
    const copied = await navigator.clipboard.readText();
    expect(copied).not.toMatch(/^M-40@/);
    expect(copied).toContain(`capture=${id}`);
    await user.click(within(line).getAllByRole('button')[0] as HTMLElement);
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ tab: 'transcript', capture: id });
    });
    expect((router.state.location.search as { t?: number }).t).toBeGreaterThan(0);
    // The player was not started on the other note's local time.
    expect(document.querySelector('video')).toBeNull();
  });
});
