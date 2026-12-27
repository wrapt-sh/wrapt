import { screen } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import { mockPhone } from '@/test/phone';
import { open, setupMeetingsWorld } from './harness';

/* Meetings on a phone (OS3e): no recorder; the media player rule is the phone breakpoint. */
setupMeetingsWorld();

let restore: (() => void) | undefined;
afterEach(() => {
  restore?.();
  restore = undefined;
});

describe('Meetings on a phone', () => {
  it('replaces the recorder panels by a note', async () => {
    restore = mockPhone();
    await open('/meetings/recorder');
    expect(await screen.findByText(/The recorder is on desktop/)).toBeVisible();
    expect(screen.queryByRole('region', { name: 'Connections' })).toBeNull();
  });
});
