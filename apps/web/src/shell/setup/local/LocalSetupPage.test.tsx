import { render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { LocalSetupAnswers } from '@/boot/desktop';
import { createFakeLocation } from '@/boot/location';
import { createStubApi } from '@/data/api';
import { isPublicPath, PublicApp } from '@/shell/onboarding/public/PublicApp';
import type { LocalSetupRun } from './local-setup';
import { LocalSetupPage } from './LocalSetupPage';

type Global = Window & { __TAURI__?: unknown };

const ANSWERS: LocalSetupAnswers = {
  plugins: ['tasks'],
  worktreesAcknowledged: true,
  credentials: [
    {
      account: 'claude',
      tool: 'claude',
      provider: 'anthropic',
      credentialType: 'claude_oauth_token',
      secret: 'sk-ant-oat01-fictional-token',
    },
  ],
};

function inTheApp(take: unknown) {
  const invoked: string[] = [];
  (window as Global).__TAURI__ = {
    core: {
      invoke: (command: string) => {
        invoked.push(command);
        return Promise.resolve(command === 'take_local_setup' ? take : null);
      },
    },
  };
  return invoked;
}

afterEach(() => {
  delete (window as Global).__TAURI__;
});

const notFound = () => screen.findByRole('heading', { name: 'Page not found' });

describe('LocalSetupPage', () => {
  it('is Not found outside the desktop app, and calls nothing', async () => {
    const request = vi.fn();
    const run = vi.fn(() => Promise.resolve());
    render(<LocalSetupPage api={createStubApi({ request })} run={run} />);
    expect(await notFound()).toBeVisible();
    expect(screen.getByRole('link', { name: 'Go to Home' })).toHaveAttribute('href', '/');
    expect(request).not.toHaveBeenCalled();
    expect(run).not.toHaveBeenCalled();
  });

  it('is Not found when the app has no answers for this page', async () => {
    const invoked = inTheApp(null);
    const run = vi.fn(() => Promise.resolve());
    render(<LocalSetupPage api={createStubApi()} run={run} />);
    expect(await notFound()).toBeVisible();
    expect(invoked).toEqual(['take_local_setup']);
    expect(run).not.toHaveBeenCalled();
  });

  it('takes the answers once and runs the setup with them, showing no secret', async () => {
    const invoked = inTheApp(ANSWERS);
    const runs: LocalSetupRun[] = [];
    const run = vi.fn((given: LocalSetupRun) => {
      runs.push(given);
      return Promise.resolve();
    });
    const { container, rerender } = render(<LocalSetupPage api={createStubApi()} run={run} />);
    await waitFor(() => {
      expect(run).toHaveBeenCalledTimes(1);
    });
    rerender(<LocalSetupPage api={createStubApi()} run={run} />);
    expect(runs[0]?.answers).toEqual(ANSWERS);
    expect(invoked.filter((c) => c === 'take_local_setup')).toHaveLength(1);
    expect(screen.getByRole('status')).toHaveTextContent('Setting up Wrapt');
    expect(screen.queryByRole('heading', { name: 'Page not found' })).toBeNull();
    expect(container.innerHTML).not.toContain('sk-ant-oat01');
  });
});

describe('the public route /setup/local', () => {
  it('is served before sign-in', () => {
    expect(isPublicPath('/setup/local')).toBe(true);
  });

  it('renders the hidden page, which is Not found in a browser', async () => {
    render(
      <PublicApp
        api={createStubApi()}
        location={createFakeLocation('/setup/local')}
        replaceUrl={() => undefined}
      />,
    );
    expect(await notFound()).toBeVisible();
  });
});
