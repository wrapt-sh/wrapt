import { ApiError } from '@wrapt/api-client/query';
import {
  createMemoryHistory,
  createRootRoute,
  createRouter,
  RouterProvider,
} from '@tanstack/react-router';
import { act, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { isStepUpRequired, stepUpHref, useStepUp, type StepUp } from './StepUp';

const stepUpError = new ApiError({ kind: 'step_up_required', status: 403 });

function Probe({ onReady }: { onReady: (s: StepUp) => void }) {
  const stepUp = useStepUp();
  onReady(stepUp);
  return <div data-testid="probe">{stepUp.prompt}</div>;
}

async function mount(url: string) {
  let latest: StepUp | undefined;
  const root = createRootRoute({
    component: () => (
      <Probe
        onReady={(s) => {
          latest = s;
        }}
      />
    ),
  });
  const router = createRouter({
    routeTree: root,
    history: createMemoryHistory({ initialEntries: [url] }),
  });
  await router.load();
  render(<RouterProvider router={router} />);
  await screen.findByTestId('probe');
  return () => {
    if (!latest) throw new Error('not mounted');
    return latest;
  };
}

describe('step-up (plan D18)', () => {
  it('recognises only a step_up_required ApiError', () => {
    expect(isStepUpRequired(stepUpError)).toBe(true);
    expect(isStepUpRequired(new ApiError({ kind: 'forbidden', status: 403 }))).toBe(false);
    expect(isStepUpRequired(new Error('x'))).toBe(false);
  });

  it('builds /auth/login?step_up=1&return=<encoded path, search and hash>', () => {
    expect(stepUpHref('/settings/tokens?a=1&b=2#row')).toBe(
      `/auth/login?step_up=1&return=${encodeURIComponent('/settings/tokens?a=1&b=2#row')}`,
    );
  });

  it('shows "Confirm it\'s you" with a link back to the current path, search and hash', async () => {
    const current = await mount('/settings/tokens?x=1#t');
    expect(screen.queryByText("Confirm it's you")).toBeNull();
    act(() => {
      expect(current().handle(stepUpError)).toBe(true);
    });
    expect(await screen.findByText("Confirm it's you")).toBeVisible();
    expect(screen.getByRole('link', { name: 'Sign in again' })).toHaveAttribute(
      'href',
      `/auth/login?step_up=1&return=${encodeURIComponent('/settings/tokens?x=1#t')}`,
    );
  });

  it('ignores other errors and can be dismissed', async () => {
    const user = userEvent.setup();
    const current = await mount('/settings/tokens');
    act(() => {
      expect(current().handle(new ApiError({ kind: 'server', status: 500 }))).toBe(false);
    });
    expect(current().required).toBe(false);
    act(() => {
      current().handle(stepUpError);
    });
    await user.click(await screen.findByRole('button', { name: 'Not now' }));
    expect(screen.queryByText("Confirm it's you")).toBeNull();
    expect(current().required).toBe(false);
  });
});
