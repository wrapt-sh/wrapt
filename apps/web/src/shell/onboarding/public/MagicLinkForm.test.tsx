import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { runAxe } from '@/test/axe';
import { fakePublicApi, type FakeRoutes } from './fixtures';
import { MagicLinkForm } from './MagicLinkForm';

const ACCEPTED: FakeRoutes = {
  'POST /auth/magic-link/request': { data: { status: 'accepted' } },
};

function setup(routes: FakeRoutes = ACCEPTED, props: { ret?: string; onBack?: () => void } = {}) {
  const { api, calls } = fakePublicApi(routes);
  const view = render(
    <MagicLinkForm
      api={api}
      instanceName="Acme"
      {...(props.ret === undefined ? {} : { ret: props.ret })}
      {...(props.onBack === undefined ? {} : { onBack: props.onBack })}
    />,
  );
  return { calls, ...view };
}

async function ask(address = 'maya.lind@wrapt.example') {
  await userEvent.type(screen.getByLabelText('Email'), address);
  await userEvent.click(screen.getByRole('button', { name: 'Send the link' }));
}

describe('MagicLinkForm request', () => {
  it('asks for an address and shows the same answer whatever it is', async () => {
    const { calls } = setup();
    expect(screen.getByRole('heading', { name: 'Email me a sign-in link' })).toBeVisible();
    await ask('nobody@wrapt.example');
    expect(await screen.findByRole('heading', { name: 'Check your email' })).toBeVisible();
    expect(screen.getByText('nobody@wrapt.example')).toBeVisible();
    expect(screen.getByText(/the same answer for every address/)).toBeVisible();
    expect(calls).toEqual([
      { key: 'POST /auth/magic-link/request', body: { email: 'nobody@wrapt.example' } },
    ]);
  });

  it('keeps the button off until there is an address', () => {
    setup();
    expect(screen.getByRole('button', { name: 'Send the link' })).toBeDisabled();
  });

  it('sends the return path when there is one', async () => {
    const { calls } = setup(ACCEPTED, { ret: '/boards' });
    await ask();
    await screen.findByRole('heading', { name: 'Check your email' });
    expect(calls[0]?.body).toEqual({ email: 'maya.lind@wrapt.example', return: '/boards' });
  });

  it('looks the same when the server throttles the request', async () => {
    setup({
      'POST /auth/magic-link/request': {
        status: 429,
        body: { error: 'try_again_later' },
        headers: { 'Retry-After': '60' },
      },
    });
    await ask();
    expect(await screen.findByRole('heading', { name: 'Check your email' })).toBeVisible();
  });

  it('says the method is not available on a 404', async () => {
    setup({ 'POST /auth/magic-link/request': { status: 404 } });
    await ask();
    expect(await screen.findByRole('alert')).toHaveTextContent('Email sign-in is not available');
    expect(screen.queryByRole('heading', { name: 'Check your email' })).toBeNull();
  });

  it('shows a failure and stays on the form', async () => {
    setup({ 'POST /auth/magic-link/request': { status: 503, body: { error: 'unavailable' } } });
    await ask();
    expect(await screen.findByRole('alert')).toHaveTextContent('Something went wrong. Try again.');
    expect(screen.getByLabelText('Email')).toBeVisible();
  });

  it('offers a way back to the other methods only when it has somewhere to go', async () => {
    const onBack = vi.fn();
    const first = setup(ACCEPTED, { onBack });
    await userEvent.click(screen.getByRole('button', { name: 'Back to sign-in' }));
    expect(onBack).toHaveBeenCalledOnce();
    first.unmount();
    setup();
    expect(screen.queryByRole('button', { name: 'Back to sign-in' })).toBeNull();
  });
});

describe('MagicLinkForm sent', () => {
  it('sends it again with the same address', async () => {
    const { calls } = setup();
    await ask();
    await userEvent.click(await screen.findByRole('button', { name: 'Send it again' }));
    expect(await screen.findByRole('status')).toHaveTextContent('a new link is on its way');
    expect(calls.map((c) => c.body)).toEqual([
      { email: 'maya.lind@wrapt.example' },
      { email: 'maya.lind@wrapt.example' },
    ]);
  });

  it('goes back to the form to use a different address', async () => {
    setup();
    await ask();
    await userEvent.click(await screen.findByRole('button', { name: 'Use a different address' }));
    expect(await screen.findByLabelText('Email')).toBeVisible();
  });

  it('has no axe violations on the form and on the sent state', async () => {
    const view = setup();
    expect(await runAxe(view.container)).toEqual([]);
    await ask();
    await screen.findByRole('heading', { name: 'Check your email' });
    expect(await runAxe(view.container)).toEqual([]);
  });
});
