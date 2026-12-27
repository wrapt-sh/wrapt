import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { open, setupLoopsWorld } from './harness';

setupLoopsWorld();

describe('a new loop from a thread composer (?new=1&prompt=)', () => {
  it('opens the dialog with the first line as the name and the text as instructions', async () => {
    const app = await open('/loops?new=1&prompt=Watch%20the%20deploys%0Aand%20tell%20me');
    const d = within(await screen.findByRole('dialog', { name: /loop$/ }));
    expect(await d.findByRole('textbox', { name: 'Name' })).toHaveValue('Watch the deploys');
    expect(d.getByRole('textbox', { name: /instructions/i })).toHaveValue(
      'Watch the deploys\nand tell me',
    );
    await userEvent.setup().click(d.getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByTestId('loop-dialog')).toBeNull();
    });
    expect(app.router.state.location.search).not.toHaveProperty('new');
    expect(app.router.state.location.search).not.toHaveProperty('prompt');
  });

  // A draft may be 20,000 characters: it leaves the address bar and history once it is read.
  it('takes the prompt off the URL once read, and the dialog keeps the text', async () => {
    const app = await open('/loops?new=1&prompt=Watch%20the%20deploys%0Aand%20tell%20me');
    const d = within(await screen.findByRole('dialog', { name: /loop$/ }));
    await waitFor(() => {
      expect(app.router.state.location.search).not.toHaveProperty('prompt');
    });
    expect(app.router.state.location.search).toMatchObject({ new: 1 });
    expect(app.router.history.length).toBe(1);
    expect(await d.findByRole('textbox', { name: 'Name' })).toHaveValue('Watch the deploys');
    expect(d.getByRole('textbox', { name: /instructions/i })).toHaveValue(
      'Watch the deploys\nand tell me',
    );
  });

  it('keeps the prompt for a template chosen once the templates load', async () => {
    const app = await open(
      '/loops?new=1&template=weekly_digest&prompt=Watch%20the%20deploys%0Aand%20tell%20me',
    );
    const d = within(await screen.findByRole('dialog', { name: /loop$/ }));
    await waitFor(() => {
      expect(d.getByRole('button', { name: 'Weekly work digest' })).toHaveAttribute(
        'aria-pressed',
        'true',
      );
    });
    expect(app.router.state.location.search).not.toHaveProperty('prompt');
    expect(d.getByRole('textbox', { name: 'Name' })).toHaveValue('Watch the deploys');
  });

  it('does not bring an old prompt back to the next new loop', async () => {
    const user = userEvent.setup();
    const app = await open('/loops?new=1&prompt=Watch%20the%20deploys');
    const d = within(await screen.findByRole('dialog', { name: /loop$/ }));
    expect(await d.findByRole('textbox', { name: 'Name' })).toHaveValue('Watch the deploys');
    await user.click(d.getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByTestId('loop-dialog')).toBeNull();
    });
    await act(async () => {
      await app.router.navigate({ to: '/loops', search: { new: 1 } });
    });
    const next = within(await screen.findByRole('dialog', { name: /loop$/ }));
    expect(await next.findByRole('textbox', { name: 'Name' })).toHaveValue('');
  });
});
