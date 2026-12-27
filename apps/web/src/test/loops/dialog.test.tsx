import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockLoops } from '@/mocks/loops';
import { mockNotes } from '@/mocks/notes';
import { mockThreads } from '@/mocks/threads';
import { modules } from '@/modules';
import { open, queryClient, setupLoopsWorld, writesTo } from './harness';

setupLoopsWorld();

type User = ReturnType<typeof userEvent.setup>;

const zone = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
const dialog = () => screen.findByRole('dialog', { name: /loop$/ });
const inDialog = async () => within(await dialog());
const created = () => writesTo('/api/v1/loops').filter((w) => w.method === 'POST');
const createdBody = () => created()[0]?.body as Record<string, unknown>;

/** Picks an option of a Select by the trigger's accessible name. */
async function choose(user: User, name: string | RegExp, option: string | RegExp) {
  const d = await inDialog();
  await user.click(await d.findByRole('combobox', { name }));
  await user.click(await screen.findByRole('option', { name: option }));
}

async function newLoop(url = '/loops/L-2?new=1', session?: { user: number }) {
  const app = await open(url, session);
  await dialog();
  const user = userEvent.setup();
  return { ...app, user };
}

describe('the copy of the dialog (D14)', () => {
  it('has no description under the title and no reads group', async () => {
    await newLoop();
    const d = await inDialog();
    expect(
      screen.queryByText(
        'Recurring work for an agent or a coded workflow, with the data you allow.',
      ),
    ).toBeNull();
    expect(d.queryByText(/with the data you allow/)).toBeNull();
    expect(d.queryByRole('group', { name: 'It can read' })).toBeNull();
    expect(d.getByRole('group', { name: 'It can write' })).toBeInTheDocument();
  });
});

describe('opening the dialog (D11)', () => {
  it('opens from the New loop button and closing removes the search', async () => {
    const app = await open('/loops/L-2');
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'New loop' }));
    const d = await dialog();
    expect(d).toHaveAttribute('data-mode', 'new');
    expect(app.router.state.location.search).toMatchObject({ new: 1 });
    await user.click(within(d).getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByTestId('loop-dialog')).toBeNull();
    });
    expect(app.router.state.location.search).not.toHaveProperty('new');
  });

  it('opens from ?new=1 and preselects ?template=', async () => {
    await open('/loops/L-2?new=1&template=weekly_digest');
    const d = await inDialog();
    expect(await d.findByRole('textbox', { name: 'Name' })).toHaveValue('Weekly work digest');
    expect(d.getByRole('button', { name: 'Weekly work digest' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
  });

  it('opens from the palette command, whose href is the ?new=1 link', async () => {
    const command = modules
      .find((m) => m.id === 'loops')
      ?.commands()
      .find((c) => c.id === 'loops.new');
    expect(command).toMatchObject({ title: 'New loop' });
    const href = command && 'href' in command ? command.href : undefined;
    expect(href).toBe('/loops?new=1');
    const { router } = await open('/loops/L-2');
    await screen.findByRole('heading', { level: 2, name: 'Enrich paying customers' });
    await router.navigate({ href: href ?? '' } as never);
    expect(await dialog()).toHaveAttribute('data-mode', 'new');
  });
});

describe('opened at /loops?new=1 (carried over from E1)', () => {
  it('keeps what was typed when the list loads, and stays on /loops while the dialog is open', async () => {
    const { router, user } = await newLoop('/loops?new=1');
    const d = await inDialog();
    const name = await d.findByRole('textbox', { name: 'Name' });
    await user.type(name, 'Typed before the list');
    // The list loads behind the dialog; /loops used to hand over to the first loop and remount.
    await screen.findAllByText('Enrich new CRM companies');
    await new Promise((resolve) => setTimeout(resolve, 100));
    expect(router.state.location.pathname).toBe('/loops');
    expect(screen.getAllByRole('dialog')).toHaveLength(1);
    expect(await (await inDialog()).findByRole('textbox', { name: 'Name' })).toHaveValue(
      'Typed before the list',
    );
  });

  it('hands over to the first loop once the dialog is cancelled', async () => {
    const { router, user } = await newLoop('/loops?new=1');
    await screen.findAllByText('Enrich new CRM companies');
    await user.click(within(await dialog()).getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/loops\/L-\d+$/);
    });
    expect(router.state.location.search).not.toHaveProperty('new');
  });

  it('creates the loop from there and lands on its draft', async () => {
    const { router, user } = await newLoop('/loops?new=1');
    const d = await inDialog();
    await user.type(await d.findByRole('textbox', { name: 'Name' }), 'Made from the palette');
    await screen.findAllByText('Enrich new CRM companies');
    await user.click(d.getByRole('button', { name: /Create loop/ }));
    await waitFor(() => {
      expect(created()).toHaveLength(1);
    });
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/loops\/L-\d+$/);
    });
    expect(createdBody()).toMatchObject({ name: 'Made from the palette' });
  });
});

describe('start from (templates)', () => {
  it('lists the server templates and Custom; the unavailable one is disabled with its reason', async () => {
    await newLoop();
    const d = await inDialog();
    expect(await d.findByRole('button', { name: 'Weekly work digest' })).toBeEnabled();
    const triage = d.getByRole('button', { name: /Triage production errors/ });
    expect(triage).toBeDisabled();
    expect(triage).toHaveAttribute('title', expect.stringContaining('sandbox host'));
    expect(d.getByText(/Not available yet/)).not.toHaveTextContent('Phase');
    expect(d.getByRole('button', { name: 'Custom' })).toHaveAttribute('aria-pressed', 'true');
  });

  it('choosing the digest fills name, instructions, schedule and inputs and locks reads, writes and results', async () => {
    const { user } = await newLoop();
    const d = await inDialog();
    await user.click(await d.findByRole('button', { name: 'Weekly work digest' }));
    expect(d.getByRole('textbox', { name: 'Name' })).toHaveValue('Weekly work digest');
    expect(d.getByRole<HTMLTextAreaElement>('textbox', { name: 'Instructions' }).value).toContain(
      'Every Monday morning',
    );
    expect(d.getByRole('combobox', { name: 'When' })).toHaveTextContent('Mondays at 08:00');
    // The template's writes and results are shown as read-only; reads are not asked (D13).
    expect(d.queryByRole('group', { name: 'It can read' })).toBeNull();
    expect(d.getByText('Create notes')).toBeInTheDocument();
    expect(d.getByText('Apply automatically')).toBeInTheDocument();
    expect(d.queryByRole('radiogroup', { name: 'Kind' })).toBeNull();
    // Its inputs.
    expect(d.getByRole('combobox', { name: 'Notes space' })).toBeInTheDocument();
    expect(d.getByRole('spinbutton', { name: 'Period in days' })).toHaveValue(7);
    // Back to Custom restores the editable parts.
    await user.click(d.getByRole('button', { name: 'Custom' }));
    expect(
      within(d.getByRole('group', { name: 'It can write' })).getAllByRole('checkbox'),
    ).toHaveLength(2);
    expect(d.queryByRole('combobox', { name: 'Notes space' })).toBeNull();
  });

  it('creates the digest from its template: body, Idempotency-Key and the draft opens', async () => {
    const { user, router } = await newLoop();
    const d = await inDialog();
    await user.click(await d.findByRole('button', { name: 'Weekly work digest' }));
    await choose(user, 'Notes space', 'Product');
    await user.click(d.getByRole('button', { name: 'Create loop' }));
    await waitFor(() => {
      expect(created()).toHaveLength(1);
    });
    expect(createdBody()).toEqual({
      name: 'Weekly work digest',
      definition: {
        template: 'weekly_digest',
        inputs: { space: expect.any(String) as string, period_days: 7 },
        instructions: expect.stringContaining('Every Monday morning') as string,
        triggers: [{ kind: 'cron', cron: '0 8 * * 1', timezone: 'UTC', catch_up: 'none' }],
      },
    });
    expect(created()[0]?.idempotencyKey).toBeTruthy();
    const space = (createdBody()['definition'] as { inputs: { space: string } }).inputs.space;
    expect(mockNotes.spaces.get(space)?.name).toBe('Product');
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/loops\/L-\d+$/);
    });
    const key = router.state.location.pathname.split('/').pop() ?? '';
    expect(mockLoops.loops.get(key)?.status).toBe('draft');
    await waitFor(() => {
      expect(screen.queryByTestId('loop-dialog')).toBeNull();
    });
    expect(await screen.findByRole('button', { name: 'Test' })).toBeInTheDocument();
  });

  it('the digest sends an explicit manual trigger for Only when started, so its default schedule does not return', async () => {
    const { user, router } = await newLoop();
    const d = await inDialog();
    await user.click(await d.findByRole('button', { name: 'Weekly work digest' }));
    await choose(user, 'Notes space', 'Product');
    await choose(user, 'When', 'Only when started');
    await user.click(d.getByRole('button', { name: 'Create loop' }));
    await waitFor(() => {
      expect(created()).toHaveLength(1);
    });
    expect((createdBody()['definition'] as { triggers: unknown }).triggers).toEqual([
      { kind: 'manual' },
    ]);
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/loops\/L-\d+$/);
    });
    const key = router.state.location.pathname.split('/').pop() ?? '';
    const version = mockLoops.loops.get(key)?.versions[0];
    expect(version?.definition['triggers']).toEqual([{ kind: 'manual' }]);
  });
});

describe('a custom loop', () => {
  it('shows the Agent control only for a VM and creates an agent loop by default', async () => {
    const { user } = await newLoop();
    const d = await inDialog();
    const kind = d.getByRole('radiogroup', { name: 'Kind' });
    expect(within(kind).getByRole('radio', { name: 'Agent, no machine' })).toBeChecked();
    expect(d.queryByRole('radiogroup', { name: 'Agent' })).toBeNull();
    await user.click(within(kind).getByRole('radio', { name: 'VM' }));
    const agent = d.getByRole('radiogroup', { name: 'Agent' });
    expect(within(agent).getByRole('radio', { name: 'Claude Code' })).toBeChecked();
    await user.click(within(agent).getByRole('radio', { name: 'Codex' }));
    await user.click(within(kind).getByRole('radio', { name: 'Agent, no machine' }));
    expect(d.queryByRole('radiogroup', { name: 'Agent' })).toBeNull();
  });

  it('sends writes, results with a threshold and the task mode, and no modules (D13)', async () => {
    const { user } = await newLoop();
    const d = await inDialog();
    await user.type(d.getByRole('textbox', { name: 'Name' }), '  Competitor watch ');
    await user.type(d.getByRole('textbox', { name: 'Instructions' }), 'Check the sites weekly.');
    expect(d.queryByRole('group', { name: 'It can read' })).toBeNull();
    expect(d.queryByRole('checkbox', { name: 'Web search' })).toBeNull();
    await user.click(
      within(d.getByRole('group', { name: 'It can write' })).getByRole('checkbox', {
        name: 'Notes',
      }),
    );
    await choose(user, 'Results', /confidence threshold/);
    const threshold = d.getByRole('spinbutton', { name: 'Confidence threshold (%)' });
    await user.clear(threshold);
    await user.type(threshold, '90');
    await choose(user, 'Tasks', 'Create tasks');
    await user.click(d.getByRole('button', { name: 'Create loop' }));
    await waitFor(() => {
      expect(created()).toHaveLength(1);
    });
    expect(createdBody()).toEqual({
      name: 'Competitor watch',
      definition: {
        class: 'agent',
        instructions: 'Check the sites weekly.',
        reads: { integrations: [], internet: { search: false, fetch: false } },
        writes: ['notes.create'],
        output: { policy: 'direct_above', min_confidence: 0.9 },
        task_mode: 'create',
        triggers: [{ kind: 'cron', cron: '0 * * * *', timezone: zone }],
      },
    });
  });

  it('a VM loop picks a project and sends machine.project, never machine.repos (G2)', async () => {
    const { user } = await newLoop();
    const d = await inDialog();
    expect(d.queryByRole('combobox', { name: 'Project' })).toBeNull();
    await user.type(d.getByRole('textbox', { name: 'Name' }), 'Repo triage');
    await user.click(d.getByRole('radio', { name: 'VM' }));
    expect(d.getByRole('combobox', { name: 'Project' })).toHaveTextContent('No project');
    await choose(user, 'Project', 'Website');
    await user.click(d.getByRole('button', { name: 'Create loop' }));
    await waitFor(() => {
      expect(created()).toHaveLength(1);
    });
    const definition = createdBody()['definition'] as { machine?: Record<string, unknown> };
    expect(definition.machine).toEqual({ project: expect.any(String) as string });
    expect(definition.machine).not.toHaveProperty('repos');
    expect(mockThreads.projects.get(String(definition.machine?.['project']))?.name).toBe('Website');
  });

  it('a VM loop with no project sends no machine, and an agent loop has no Project (G2)', async () => {
    const { user } = await newLoop();
    const d = await inDialog();
    await user.type(d.getByRole('textbox', { name: 'Name' }), 'Repo triage');
    await user.click(d.getByRole('radio', { name: 'VM' }));
    await user.click(d.getByRole('button', { name: 'Create loop' }));
    await waitFor(() => {
      expect(created()).toHaveLength(1);
    });
    expect(createdBody()['definition']).not.toHaveProperty('machine');
    expect(d.queryByText(/names repos directly/)).toBeNull();
  });

  it('sends a VM loop with its agent', async () => {
    const { user } = await newLoop();
    const d = await inDialog();
    await user.type(d.getByRole('textbox', { name: 'Name' }), 'Repo triage');
    await user.click(d.getByRole('radio', { name: 'VM' }));
    await user.click(d.getByRole('radio', { name: 'Codex' }));
    await user.click(d.getByRole('button', { name: 'Create loop' }));
    await waitFor(() => {
      expect(created()).toHaveLength(1);
    });
    expect(createdBody()['definition']).toMatchObject({ class: 'sandbox', agent: 'codex' });
  });

  it('offers Create tasks only to admins', async () => {
    const { user } = await newLoop('/loops/L-2?new=1', { user: 1 });
    const d = await inDialog();
    await user.click(await d.findByRole('combobox', { name: 'Tasks' }));
    expect(await screen.findByRole('option', { name: 'Create tasks' })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
  });
});

describe('the schedule', () => {
  const PRESET_CRONS: [string, string][] = [
    ['Every hour', '0 * * * *'],
    ['Every day at 09:00', '0 9 * * *'],
    ['Weekdays at 08:00', '0 8 * * 1-5'],
    ['Mondays at 08:00', '0 8 * * 1'],
    ['Every night at 02:00', '0 2 * * *'],
  ];

  it.each(PRESET_CRONS)('maps "%s" to %s in the viewer zone', async (label, cron) => {
    const { user } = await newLoop();
    const d = await inDialog();
    await user.type(d.getByRole('textbox', { name: 'Name' }), 'A loop');
    await choose(user, 'When', label);
    await user.click(d.getByRole('button', { name: 'Create loop' }));
    await waitFor(() => {
      expect(created()).toHaveLength(1);
    });
    expect((createdBody()['definition'] as { triggers: unknown }).triggers).toEqual([
      { kind: 'cron', cron, timezone: zone },
    ]);
  });

  it('shows the next five fires of the schedule', async () => {
    const { user } = await newLoop();
    const d = await inDialog();
    await choose(user, 'When', 'Weekdays at 08:00');
    const fires = await d.findByRole('list', { name: 'Next fires' });
    await waitFor(() => {
      expect(within(fires).getAllByRole('listitem')).toHaveLength(5);
    });
  });

  it('Custom schedule validates the cron, previews five fires and sends it with the zone', async () => {
    const { user } = await newLoop();
    const d = await inDialog();
    await user.type(d.getByRole('textbox', { name: 'Name' }), 'A loop');
    await choose(user, 'When', 'Custom schedule…');
    const cron = d.getByRole('textbox', { name: 'Cron pattern' });
    await user.type(cron, 'not a cron');
    expect(await d.findByText(/5-field cron pattern/)).toBeInTheDocument();
    expect(cron).toHaveAttribute('aria-invalid', 'true');
    await user.click(d.getByRole('button', { name: 'Create loop' }));
    expect(created()).toHaveLength(0);

    await user.clear(cron);
    await user.type(cron, '15 7 * * 2');
    const fires = await d.findByRole('list', { name: 'Next fires' });
    await waitFor(() => {
      expect(within(fires).getAllByRole('listitem')).toHaveLength(5);
    });
    expect(d.getByRole('combobox', { name: 'Time zone' })).toHaveTextContent(zone);
    await user.click(d.getByRole('button', { name: 'Create loop' }));
    await waitFor(() => {
      expect(created()).toHaveLength(1);
    });
    expect((createdBody()['definition'] as { triggers: unknown }).triggers).toEqual([
      { kind: 'cron', cron: '15 7 * * 2', timezone: zone },
    ]);
  });

  it('Only when started sends an explicit manual trigger and no schedule is previewed', async () => {
    const { user } = await newLoop();
    const d = await inDialog();
    await user.type(d.getByRole('textbox', { name: 'Name' }), 'By hand');
    await choose(user, 'When', 'Only when started');
    expect(d.queryByRole('list', { name: 'Next fires' })).toBeNull();
    await user.click(d.getByRole('button', { name: 'Create loop' }));
    await waitFor(() => {
      expect(created()).toHaveLength(1);
    });
    expect((createdBody()['definition'] as { triggers: unknown }).triggers).toEqual([
      { kind: 'manual' },
    ]);
  });

  it('offers When something happens, disabled, with the reason', async () => {
    await newLoop();
    const d = await inDialog();
    const event = d.getByRole('radio', { name: /When something happens/ });
    expect(event).toBeDisabled();
    expect(d.getByText('Created by agents and templates; editing comes later')).toBeInTheDocument();
    expect(d.getByRole('radio', { name: /On a schedule/ })).toBeChecked();
  });
});

describe('refusals', () => {
  it('refuses an empty name without sending, focusing the field', async () => {
    const { user } = await newLoop();
    const d = await inDialog();
    await user.click(d.getByRole('button', { name: 'Create loop' }));
    const name = d.getByRole('textbox', { name: 'Name' });
    expect(name).toHaveAttribute('aria-invalid', 'true');
    expect(name).toHaveFocus();
    expect(d.getByText('Name the loop to create it')).toBeInTheDocument();
    expect(created()).toHaveLength(0);
  });

  it('asks for the digest space before sending', async () => {
    const { user } = await newLoop();
    const d = await inDialog();
    await user.click(await d.findByRole('button', { name: 'Weekly work digest' }));
    await user.click(d.getByRole('button', { name: 'Create loop' }));
    expect(await d.findByText('Choose the space for the digest note')).toBeInTheDocument();
    expect(created()).toHaveLength(0);
  });

  it('puts a 422 pointer on its field and keeps the dialog open', async () => {
    const { user } = await newLoop();
    const d = await inDialog();
    await user.click(await d.findByRole('button', { name: 'Weekly work digest' }));
    await choose(user, 'Notes space', 'Product');
    const period = d.getByRole('spinbutton', { name: 'Period in days' });
    await user.clear(period);
    await user.type(period, '400');
    await user.click(d.getByRole('button', { name: 'Create loop' }));
    await waitFor(() => {
      expect(period).toHaveAttribute('aria-invalid', 'true');
    });
    expect(created()).toHaveLength(1);
    expect(screen.getByTestId('loop-dialog')).toBeInTheDocument();
    // The person fixes it and creates again: a new key, since the body changed.
    await user.clear(period);
    await user.type(period, '14');
    await user.click(d.getByRole('button', { name: 'Create loop' }));
    await waitFor(() => {
      expect(created()).toHaveLength(2);
    });
    expect(created()[1]?.idempotencyKey).not.toBe(created()[0]?.idempotencyKey);
  });

  it('puts a bad task link on its field', async () => {
    const { user } = await newLoop();
    const d = await inDialog();
    await user.type(d.getByRole('textbox', { name: 'Name' }), 'Linked');
    await user.type(d.getByRole('textbox', { name: 'Task (optional)' }), 'nope');
    await user.click(d.getByRole('button', { name: 'Create loop' }));
    await waitFor(() => {
      expect(d.getByRole('textbox', { name: 'Task (optional)' })).toHaveAttribute(
        'aria-invalid',
        'true',
      );
    });
  });
});

describe('Edit and Duplicate', () => {
  const menu = async (user: User, item: string) => {
    await user.click(await screen.findByRole('button', { name: 'More actions' }));
    await user.click(await screen.findByRole('menuitem', { name: item }));
  };

  it('Edit opens on the loop, saves a draft with the full definition and PATCHes a new name', async () => {
    await open('/loops/L-2');
    const user = userEvent.setup();
    await menu(user, 'Edit');
    const d = await inDialog();
    expect(await dialog()).toHaveAttribute('data-mode', 'edit');
    expect(d.queryByText('Start from')).toBeNull();
    const name = d.getByRole('textbox', { name: 'Name' });
    expect(name).toHaveValue('Enrich paying customers');
    const before = mockLoops.loops.get('L-2')?.version ?? 0;
    await user.clear(name);
    await user.type(name, 'Enrich paying accounts');
    const text = d.getByRole('textbox', { name: 'Instructions' });
    await user.clear(text);
    await user.type(text, 'Only accounts with an active plan.');
    await user.click(d.getByRole('button', { name: 'Save draft' }));
    await waitFor(() => {
      expect(writesTo('/loops/L-2:saveDraft')).toHaveLength(1);
    });
    const patch = writesTo('/loops/L-2').filter((w) => w.method === 'PATCH');
    expect(patch).toHaveLength(1);
    expect(patch[0]?.body).toEqual({ name: 'Enrich paying accounts' });
    expect(patch[0]?.ifMatch).toBe(`"${String(before)}"`);
    const save = writesTo('/loops/L-2:saveDraft')[0];
    expect(save?.ifMatch).toBe(`"${String(before + 1)}"`);
    expect(save?.idempotencyKey).toBeTruthy();
    expect((save?.body as { definition: Record<string, unknown> }).definition).toMatchObject({
      class: 'agent',
      instructions: 'Only accounts with an active plan.',
      writes: ['revenue.update_customer'],
    });
    await waitFor(() => {
      expect(screen.queryByTestId('loop-dialog')).toBeNull();
    });
    expect(
      await screen.findByRole('heading', { level: 2, name: 'Enrich paying accounts' }),
    ).toBeInTheDocument();
  });

  it('Edit of a loop with guards and scopes saves them unchanged', async () => {
    const record = mockLoops.loops.get('L-2');
    const version = record?.versions.find((v) => v.version === (record.current ?? record.draft));
    if (!record || !version) throw new Error('fixture');
    const definition = version.definition as Record<string, unknown>;
    definition['reads'] = {
      ...(definition['reads'] as object),
      integrations: ['github'],
    };
    definition['output'] = {
      ...(definition['output'] as object),
      guards: [{ name: 'no_pii', kind: 'regex' }],
    };
    const expected = structuredClone(definition);
    await open('/loops/L-2');
    const user = userEvent.setup();
    await menu(user, 'Edit');
    const d = await inDialog();
    const text = d.getByRole('textbox', { name: 'Instructions' });
    await user.type(text, ' More.');
    await user.click(d.getByRole('button', { name: 'Save draft' }));
    await waitFor(() => {
      expect(writesTo('/loops/L-2:saveDraft')).toHaveLength(1);
    });
    const saved = (writesTo('/loops/L-2:saveDraft')[0]?.body as { definition: unknown }).definition;
    expect(saved).toEqual({
      ...expected,
      instructions: `${String(expected['instructions'])} More.`,
    });
  });

  it('Edit does not PATCH when the name is unchanged', async () => {
    await open('/loops/L-2');
    const user = userEvent.setup();
    await menu(user, 'Edit');
    const d = await inDialog();
    const text = d.getByRole('textbox', { name: 'Instructions' });
    await user.type(text, ' Also churned ones.');
    await user.click(d.getByRole('button', { name: 'Save draft' }));
    await waitFor(() => {
      expect(writesTo('/loops/L-2:saveDraft')).toHaveLength(1);
    });
    expect(writesTo('/loops/L-2').filter((w) => w.method === 'PATCH')).toHaveLength(0);
  });

  it('Edit after a refresh sends the original version and does not revert their name', async () => {
    await open('/loops/L-2');
    const user = userEvent.setup();
    await menu(user, 'Edit');
    const d = await inDialog();
    const record = mockLoops.loops.get('L-2');
    if (!record) throw new Error('fixture');
    const original = record.version;
    // Another person renames the loop; a realtime refresh brings it in while the dialog is open.
    record.name = 'Their name';
    record.version += 1;
    void queryClient.invalidateQueries({ queryKey: ['loops'] });
    expect(
      await screen.findByRole('heading', { level: 2, name: 'Their name', hidden: true }),
    ).toBeInTheDocument();
    const text = d.getByRole('textbox', { name: 'Instructions' });
    await user.type(text, ' More.');
    await user.click(d.getByRole('button', { name: 'Save draft' }));
    const alert = await d.findByRole('alert');
    expect(alert).toHaveTextContent('Their name');
    expect(writesTo('/loops/L-2:saveDraft')[0]?.ifMatch).toBe(`"${String(original)}"`);
    expect(writesTo('/loops/L-2').filter((w) => w.method === 'PATCH')).toHaveLength(0);
    expect(record.name).toBe('Their name');
    expect((text as HTMLTextAreaElement).value.endsWith(' More.')).toBe(true);
  }, 20_000);

  it('Edit PATCHes a changed linked task and clears it with null', async () => {
    const record = mockLoops.loops.get('L-2');
    if (!record) throw new Error('fixture');
    record.task_ref = 'T-1';
    await open('/loops/L-2');
    const user = userEvent.setup();
    await menu(user, 'Edit');
    const d = await inDialog();
    const task = d.getByRole('textbox', { name: 'Task (optional)' });
    expect(task).toHaveValue('T-1');
    await user.clear(task);
    await user.type(task, 'T-2');
    await user.click(d.getByRole('button', { name: 'Save draft' }));
    await waitFor(() => {
      expect(screen.queryByTestId('loop-dialog')).toBeNull();
    });
    const patches = () => writesTo('/loops/L-2').filter((w) => w.method === 'PATCH');
    expect(patches()).toHaveLength(1);
    expect(patches()[0]?.body).toEqual({ task_ref: 'T-2' });
    expect(record.task_ref).toBe('T-2');

    await menu(user, 'Edit');
    const again = await inDialog();
    const field = again.getByRole('textbox', { name: 'Task (optional)' });
    expect(field).toHaveValue('T-2');
    await user.clear(field);
    await user.click(again.getByRole('button', { name: 'Save draft' }));
    await waitFor(() => {
      expect(patches()).toHaveLength(2);
    });
    expect(patches()[1]?.body).toEqual({ task_ref: null });
    await waitFor(() => {
      expect(record.task_ref).toBeNull();
    });
  }, 20_000);

  it('Duplicate prefills "Copy of …" and creates a new loop with the same definition', async () => {
    const { router } = await open('/loops/L-2');
    const user = userEvent.setup();
    await menu(user, 'Duplicate');
    const d = await inDialog();
    expect(await dialog()).toHaveAttribute('data-mode', 'duplicate');
    const name = d.getByRole('textbox', { name: 'Name' });
    expect(name).toHaveValue('Copy of Enrich paying customers');
    await user.click(d.getByRole('button', { name: 'Create loop' }));
    await waitFor(() => {
      expect(created()).toHaveLength(1);
    });
    const body = createdBody();
    expect(body['name']).toBe('Copy of Enrich paying customers');
    expect(body['definition']).toMatchObject({
      class: 'agent',
      writes: ['revenue.update_customer'],
      output: { policy: 'direct' },
    });
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/loops\/L-(?!2$)\d+$/);
    });
  });

  it('Edit on a stale version keeps the typed name and offers Keep mine / Use theirs', async () => {
    await open('/loops/L-2');
    const user = userEvent.setup();
    await menu(user, 'Edit');
    const d = await inDialog();
    const name = d.getByRole('textbox', { name: 'Name' });
    await user.clear(name);
    await user.type(name, 'My name');
    const record = mockLoops.loops.get('L-2');
    if (!record) throw new Error('fixture');
    record.name = 'Their name';
    record.version += 1;
    await user.click(d.getByRole('button', { name: 'Save draft' }));
    const alert = await d.findByRole('alert');
    expect(alert).toHaveTextContent('Their name');
    expect(name).toHaveValue('My name');
    await user.click(within(alert).getByRole('button', { name: 'Keep mine' }));
    await waitFor(() => {
      expect(screen.queryByTestId('loop-dialog')).toBeNull();
    });
    expect(record.name).toBe('My name');
  });
});

describe('a VM loop that names repos directly (G2, D9)', () => {
  const legacy = () => {
    const record = mockLoops.loops.get('L-6');
    if (!record) throw new Error('fixture');
    for (const v of record.versions) {
      delete v.definition['template'];
      v.definition['machine'] = {
        size: 'large',
        repos: [{ repo: 'acme-website', base_branch: 'trunk' }],
      };
    }
  };
  const edit = async () => {
    legacy();
    await open('/loops/L-6');
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'More actions' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Edit' }));
    return { user, d: await inDialog() };
  };

  it('opens with no project and the note, and the server refuses a save that keeps the repos', async () => {
    const { user, d } = await edit();
    expect(await d.findByRole('combobox', { name: 'Project' })).toHaveTextContent('No project');
    expect(
      d.getByText('This loop names repos directly; pick a project to publish a new version'),
    ).toBeInTheDocument();
    await user.type(d.getByRole('textbox', { name: 'Instructions' }), ' More.');
    await user.click(d.getByRole('button', { name: 'Save draft' }));
    const field = await d.findByText(/repos/i, { selector: 'p[id$="-project-error"]' });
    expect(field).toBeInTheDocument();
    expect(writesTo('/loops/L-6:saveDraft')[0]?.body).toMatchObject({
      definition: { machine: { repos: [{ repo: 'acme-website' }] } },
    });
  });

  it('picking a project replaces the repos and saves', async () => {
    const { user, d } = await edit();
    await choose(user, 'Project', 'Acme');
    await user.click(d.getByRole('button', { name: 'Save draft' }));
    await waitFor(() => {
      expect(writesTo('/loops/L-6:saveDraft')).toHaveLength(1);
    });
    const body = writesTo('/loops/L-6:saveDraft')[0]?.body as {
      definition: { machine: Record<string, unknown> };
    };
    expect(body.definition.machine).toEqual({
      size: 'large',
      project: expect.any(String) as string,
    });
    await waitFor(() => {
      expect(screen.queryByTestId('loop-dialog')).toBeNull();
    });
  });
});
