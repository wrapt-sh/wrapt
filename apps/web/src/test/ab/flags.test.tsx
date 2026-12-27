import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockAb } from '@/mocks/ab';
import { open, setupAbWorld } from './harness';

setupAbWorld();

const writes = (path: string) => mockAb.writes.filter((w) => w.path === path);
const pane = async (key: string) =>
  waitFor(() => {
    const el = document.querySelector<HTMLElement>(`[data-flag-detail="${key}"]`);
    if (!el) throw new Error(`flag ${key} is not open yet`);
    return el;
  });
const environment = (p: HTMLElement, name: string) => within(p).getByRole('group', { name });

describe('Flags list (DT10b B6)', { timeout: 20_000 }, () => {
  it('lists the flags, active first, archived marked, and opens the first one', async () => {
    const { router } = await open('/ab/flags');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/ab/flags/FF-5');
    });
    const list = within(await screen.findByRole('navigation', { name: 'Flag list' }));
    const rows = await list.findAllByRole('link');
    expect(rows.map((r) => r.getAttribute('data-flag-key'))).toEqual([
      'FF-5',
      'FF-4',
      'FF-3',
      'FF-2',
    ]);
    expect(within(rows[3] as HTMLElement).getByText('Archived')).toBeVisible();
    expect(within(rows[2] as HTMLElement).getByText('pricing-annual-default')).toBeVisible();
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/ab/flags/FF-5');
    });
  });

  it('says so when there are no flags', async () => {
    mockAb.flags = [];
    await open('/ab/flags');
    expect(await screen.findByText('No flags yet.')).toBeVisible();
  });
});

describe('Flag detail (DT10b B6)', { timeout: 20_000 }, () => {
  it('shows the rules of every environment and the tests that use the flag', async () => {
    await open('/ab/flags/FF-3');
    const p = await pane('FF-3');
    expect(within(p).getByRole('heading', { name: 'pricing-annual-default' })).toBeVisible();
    expect(within(p).getByText('Annual billing first on /pricing')).toBeVisible();
    expect(within(environment(p, 'production')).getByText(/Experiment AB-14/)).toBeVisible();
    expect(within(environment(p, 'staging')).getByText(/Force/)).toBeVisible();
    expect(
      within(environment(p, 'development')).getByText('No rules: serves the default (false).'),
    ).toBeVisible();
    const used = within(p).getByRole('region', { name: 'Used by' });
    expect(await within(used).findByText('AB-14')).toBeVisible();
  });

  it('shows a rollout with its share', async () => {
    await open('/ab/flags/FF-5');
    const p = await pane('FF-5');
    expect(within(environment(p, 'production')).getByText(/Rollout 50%/)).toBeVisible();
  });

  it('says a flag does not exist, or cannot be seen', async () => {
    await open('/ab/flags/FF-99');
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'This flag does not exist, or you cannot see it.',
    );
  });
});

describe('Rules per environment (DT10b B6)', { timeout: 20_000 }, () => {
  it('saves the edited rollout share with the flag version as If-Match', async () => {
    const user = userEvent.setup();
    await open('/ab/flags/FF-5');
    const p = await pane('FF-5');
    await user.click(within(p).getByRole('button', { name: 'Edit rules, production' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Edit rules: production' }));
    const share = dialog.getByLabelText('Rule 1 share (%)');
    await user.clear(share);
    await user.type(share, '75');
    await user.type(dialog.getByLabelText('Reason (optional)'), 'Widen the rollout');
    await user.click(dialog.getByRole('button', { name: 'Save rules' }));
    await waitFor(() => {
      expect(
        screen.queryAllByRole('dialog').filter((d) => d.dataset['slot'] !== 'toast'),
      ).toHaveLength(0);
    });
    const put = writes('/api/v1/ab/flags/FF-5/rules/production')[0];
    expect(put?.body).toEqual({
      reason: 'Widen the rollout',
      rules: [{ kind: 'rollout', value: 21, coverage: 0.75 }],
    });
    expect(put?.ifMatch).toBe('"1"');
    expect(
      await within(environment(await pane('FF-5'), 'production')).findByText(/Rollout 75%/),
    ).toBeVisible();
  });

  it('adds a force rule with a value of the flag type and removes another', async () => {
    const user = userEvent.setup();
    await open('/ab/flags/FF-5');
    const p = await pane('FF-5');
    await user.click(within(p).getByRole('button', { name: 'Edit rules, staging' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Edit rules: staging' }));
    await user.click(dialog.getByRole('button', { name: 'Add rule' }));
    await user.type(dialog.getByLabelText('Rule 1 value'), '30');
    await user.click(dialog.getByRole('button', { name: 'Save rules' }));
    await waitFor(() => {
      expect(writes('/api/v1/ab/flags/FF-5/rules/staging')).toHaveLength(1);
    });
    expect(writes('/api/v1/ab/flags/FF-5/rules/staging')[0]?.body).toMatchObject({
      rules: [{ kind: 'force', value: 30 }],
    });
  });

  it('keeps the experiment rule read-only in the editor', async () => {
    const user = userEvent.setup();
    await open('/ab/flags/FF-3');
    const p = await pane('FF-3');
    await user.click(within(p).getByRole('button', { name: 'Edit rules, production' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Edit rules: production' }));
    expect(dialog.getByText(/Experiment AB-14/)).toBeVisible();
    expect(dialog.queryByLabelText('Rule 1 value')).toBeNull();
  });
});

describe('Kill switch (DT10b B6)', { timeout: 20_000 }, () => {
  it('asks for a reason, names the tests it stops, then turns the kill switch on', async () => {
    const user = userEvent.setup();
    await open('/ab/flags/FF-3');
    const p = await pane('FF-3');
    await user.click(within(p).getByRole('button', { name: 'Kill switch, production' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Kill switch: production' }));
    expect(dialog.getByText(/stops AB-14/)).toBeVisible();

    await user.click(dialog.getByRole('button', { name: 'Turn kill switch on' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent('Say why the kill switch goes on.');
    expect(writes('/api/v1/ab/flags/FF-3:kill')).toHaveLength(0);

    await user.type(dialog.getByLabelText('Reason'), 'Wrong price shown');
    await user.click(dialog.getByRole('button', { name: 'Turn kill switch on' }));
    await waitFor(() => {
      expect(
        screen.queryAllByRole('dialog').filter((d) => d.dataset['slot'] !== 'toast'),
      ).toHaveLength(0);
    });
    const sent = writes('/api/v1/ab/flags/FF-3:kill')[0];
    expect(sent?.body).toEqual({
      environment: 'production',
      reason: 'Wrong price shown',
      value: false,
    });
    expect(sent?.ifMatch).toBe('"1"');

    const prod = environment(await pane('FF-3'), 'production');
    expect(await within(prod).findByText('Kill switch on')).toBeVisible();
    expect(within(prod).getByText(/Wrong price shown/)).toBeVisible();
    expect(within(prod).queryByRole('button', { name: 'Kill switch, production' })).toBeNull();
  });

  it('restores the environment', async () => {
    const user = userEvent.setup();
    await open('/ab/flags/FF-4');
    let p = await pane('FF-4');
    await user.click(within(p).getByRole('button', { name: 'Kill switch, staging' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Kill switch: staging' }));
    await user.type(dialog.getByLabelText('Reason'), 'Test');
    await user.click(dialog.getByRole('button', { name: 'Turn kill switch on' }));
    p = await pane('FF-4');
    await user.click(await within(p).findByRole('button', { name: 'Restore, staging' }));
    await waitFor(() => {
      expect(writes('/api/v1/ab/flags/FF-4:restore')).toHaveLength(1);
    });
    expect(writes('/api/v1/ab/flags/FF-4:restore')[0]?.body).toEqual({ environment: 'staging' });
    await waitFor(() => {
      expect(within(environment(p, 'staging')).queryByText('Kill switch on')).toBeNull();
    });
  });

  it('offers the kill switch to a member and shows the server refusal', async () => {
    const user = userEvent.setup();
    await open('/ab/flags/FF-4', { user: 1 });
    const p = await pane('FF-4');
    await user.click(within(p).getByRole('button', { name: 'Kill switch, staging' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Kill switch: staging' }));
    await user.type(dialog.getByLabelText('Reason'), 'x');
    await user.click(dialog.getByRole('button', { name: 'Turn kill switch on' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent('Reviewers and admins only');
  });

  it('lets a member named in ab.reviewers kill', async () => {
    mockAb.reviewers = ['0192f3a0-0000-7000-8000-000000000002'];
    const user = userEvent.setup();
    await open('/ab/flags/FF-4', { user: 1 });
    const p = await pane('FF-4');
    await user.click(within(p).getByRole('button', { name: 'Kill switch, staging' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Kill switch: staging' }));
    await user.type(dialog.getByLabelText('Reason'), 'x');
    await user.click(dialog.getByRole('button', { name: 'Turn kill switch on' }));
    await waitFor(() => {
      expect(writes('/api/v1/ab/flags/FF-4:kill')).toHaveLength(1);
    });
    await waitFor(async () => {
      expect(within(await pane('FF-4')).getAllByText('Kill switch on').length).toBeGreaterThan(0);
    });
  });

  it('shows the server refusal in the dialog', async () => {
    const user = userEvent.setup();
    await open('/ab/flags/FF-4');
    const p = await pane('FF-4');
    await user.click(within(p).getByRole('button', { name: 'Kill switch, staging' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Kill switch: staging' }));
    await user.type(dialog.getByLabelText('Reason'), 'x');
    const stale = mockAb.flags.find((f) => f.flag.key === 'FF-4');
    if (stale) stale.flag.version = 7;
    await user.click(dialog.getByRole('button', { name: 'Turn kill switch on' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent(/changed since you opened it/);
  });
});

describe('Archive (DT10b B6)', { timeout: 20_000 }, () => {
  it('confirms, then archives a flag nobody runs', async () => {
    const user = userEvent.setup();
    await open('/ab/flags/FF-4');
    const p = await pane('FF-4');
    await user.click(within(p).getByRole('button', { name: 'Archive flag…' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Archive flag' }));
    await user.click(dialog.getByRole('button', { name: 'Archive flag' }));
    await waitFor(() => {
      expect(writes('/api/v1/ab/flags/FF-4:archive')).toHaveLength(1);
    });
    expect(await within(await pane('FF-4')).findByText('Archived')).toBeVisible();
    expect(within(await pane('FF-4')).queryByRole('button', { name: 'Archive flag…' })).toBeNull();
  });

  it('shows why a flag in use cannot be archived', async () => {
    const user = userEvent.setup();
    await open('/ab/flags/FF-3');
    await user.click(within(await pane('FF-3')).getByRole('button', { name: 'Archive flag…' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Archive flag' }));
    await user.click(dialog.getByRole('button', { name: 'Archive flag' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent('AB-14 is running on this flag.');
  });

  it('offers Archive to a member and shows the server refusal', async () => {
    const user = userEvent.setup();
    await open('/ab/flags/FF-4', { user: 1 });
    await user.click(within(await pane('FF-4')).getByRole('button', { name: 'Archive flag…' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Archive flag' }));
    await user.click(dialog.getByRole('button', { name: 'Archive flag' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent(
      'The owner, reviewers and admins only',
    );
  });
});

describe('Change history (DT10b B6)', { timeout: 20_000 }, () => {
  it('lists the audited changes, newest first, with the person, the environment and the reason', async () => {
    await open('/ab/flags/FF-3');
    const p = await pane('FF-3');
    const history = within(within(p).getByRole('region', { name: 'Change history' }));
    const items = await history.findAllByRole('listitem');
    expect(items).toHaveLength(2);
    expect(within(items[0] as HTMLElement).getByText(/staging/)).toBeVisible();
    expect(within(items[0] as HTMLElement).getByText('Rollout started')).toBeVisible();
    expect(await within(items[0] as HTMLElement).findByText('Maya Lind')).toBeVisible();
    expect(within(items[1] as HTMLElement).getByText('Flag created')).toBeVisible();
  });

  it('adds the kill to the history', async () => {
    const user = userEvent.setup();
    await open('/ab/flags/FF-4');
    const p = await pane('FF-4');
    await user.click(within(p).getByRole('button', { name: 'Kill switch, staging' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Kill switch: staging' }));
    await user.type(dialog.getByLabelText('Reason'), 'Checkout broke');
    await user.click(dialog.getByRole('button', { name: 'Turn kill switch on' }));
    const history = within(
      within(await pane('FF-4')).getByRole('region', { name: 'Change history' }),
    );
    await waitFor(() => {
      expect(history.getAllByRole('listitem')[0]).toHaveTextContent('Kill switch turned on');
    });
    expect(history.getAllByRole('listitem')[0]).toHaveTextContent('Checkout broke');
  });
});
