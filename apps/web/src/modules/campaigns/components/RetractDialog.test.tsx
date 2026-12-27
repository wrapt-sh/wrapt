import { cleanup, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { BASE, lead } from './lead-test-kit';
import {
  installServer,
  makeCampaign,
  notify,
  renderWithQuery,
  requestsTo,
  respondWith,
} from './test-kit';
import { problem } from './page-test-kit';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.sdkMock(await importOriginal<Record<string, unknown>>());
});

const { RetractDialog } = await import('./RetractDialog');

installServer();
afterEach(cleanup);

const campaign = makeCampaign('MC-1');
const dana = lead('P-1', 'Dana Whitfield');

function mount(person = dana) {
  const onOpenChange = vi.fn();
  renderWithQuery(
    <RetractDialog
      campaign={campaign}
      lead={person}
      basis="touch"
      open
      onOpenChange={onOpenChange}
    />,
  );
  return onOpenChange;
}

describe('RetractDialog', () => {
  it('names the person and the link, and keeps the button off until a reason is typed', async () => {
    mount();
    const user = userEvent.setup();
    expect(
      await screen.findByRole('dialog', { name: /Retract the tracked touch link/ }),
    ).toBeTruthy();
    expect(screen.getByText('Dana Whitfield')).toBeTruthy();
    const button = screen.getByRole<HTMLButtonElement>('button', { name: 'Retract' });
    expect(button.disabled).toBe(true);
    await user.type(screen.getByRole('textbox', { name: /Reason/ }), '   ');
    expect(button.disabled).toBe(true);
    await user.type(screen.getByRole('textbox', { name: /Reason/ }), 'Duplicate of P-9');
    expect(button.disabled).toBe(false);
  });

  it('posts person, basis and the trimmed reason, then closes', async () => {
    respondWith(() => ({ body: dana }));
    const onOpenChange = mount();
    const user = userEvent.setup();
    await user.type(await screen.findByRole('textbox', { name: /Reason/ }), ' Internal test ');
    await user.click(screen.getByRole('button', { name: 'Retract' }));
    await waitFor(() => {
      expect(onOpenChange).toHaveBeenCalledWith(false);
    });
    const posts = requestsTo('POST', `${BASE}/leads:retract`);
    expect(posts).toHaveLength(1);
    expect(posts[0]?.body).toEqual({ person_key: 'P-1', basis: 'touch', reason: 'Internal test' });
    expect(posts[0]?.headers.get('Idempotency-Key')).toMatch(/\S+/);
  });

  it('shows a refusal as text and stays open, a 403 also as a notice', async () => {
    respondWith(() => problem(403, 'forbidden'));
    const onOpenChange = mount();
    const user = userEvent.setup();
    await user.type(await screen.findByRole('textbox', { name: /Reason/ }), 'Internal test');
    await user.click(screen.getByRole('button', { name: 'Retract' }));
    expect(await screen.findByRole('alert')).toHaveProperty(
      'textContent',
      'You can view this campaign but not change it.',
    );
    expect(notify).toHaveBeenCalled();
    expect(onOpenChange).not.toHaveBeenCalledWith(false);
  });

  it('says "Person (hidden)" without PII', async () => {
    mount(lead('P-5', null));
    expect(await screen.findByText('Person (hidden)')).toBeTruthy();
    expect(screen.queryByText('P-5')).toBeNull();
  });
});
