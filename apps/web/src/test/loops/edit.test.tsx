import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockLoops } from '@/mocks/loops';
import { addMockDraft, open, queryClient, setupLoopsWorld, writesTo } from './harness';

setupLoopsWorld();

const record = (key: string) => {
  const found = mockLoops.loops.get(key);
  if (!found) throw new Error(`no fixture ${key}`);
  return found;
};
const box = () => screen.findByRole('textbox', { name: 'Instructions' });
const menu = async (user: ReturnType<typeof userEvent.setup>, item: string) => {
  await user.click(await screen.findByRole('button', { name: 'More actions' }));
  await user.click(await screen.findByRole('menuitem', { name: item }));
};

describe('editing instructions (C3, D7a)', () => {
  it('saves a draft with the full definition and If-Match when the box loses focus', async () => {
    await open('/loops/L-2');
    const user = userEvent.setup();
    const field = await box();
    const before = record('L-2').version;
    await user.clear(field);
    await user.type(field, 'Only paying customers.');
    expect(writesTo(':saveDraft')).toHaveLength(0);
    await user.tab();
    await waitFor(() => {
      expect(writesTo('/loops/L-2:saveDraft')).toHaveLength(1);
    });
    const write = writesTo('/loops/L-2:saveDraft')[0];
    expect(write?.ifMatch).toBe(`"${String(before)}"`);
    expect(write?.idempotencyKey).toBeTruthy();
    const body = write?.body as { definition: Record<string, unknown> };
    expect(body.definition).toMatchObject({
      instructions: 'Only paying customers.',
      class: 'agent',
      writes: ['revenue.update_customer'],
      output: { policy: 'direct' },
    });
    expect(body.definition['triggers']).toBeDefined();
    expect(body.definition['reads']).toBeDefined();
    expect(await screen.findByText('Saved to the draft')).toBeInTheDocument();
    expect(await screen.findByText('Unpublished changes ·')).toBeInTheDocument();
    expect(screen.getAllByRole('button', { name: 'Publish v2' }).length).toBeGreaterThan(0);
  });

  it('does not save an unchanged box', async () => {
    await open('/loops/L-2');
    const user = userEvent.setup();
    await user.click(await box());
    await user.tab();
    expect(writesTo(':saveDraft')).toHaveLength(0);
  });

  it('is read-only for someone who cannot edit the loop', async () => {
    await open('/loops/L-2', { user: 1 });
    expect(await box()).toHaveAttribute('readonly');
  });

  it('shows the draft text and the unpublished banner for a loop with a draft', async () => {
    addMockDraft('L-2', 'Drafted instructions.');
    await open('/loops/L-2');
    expect(await box()).toHaveValue('Drafted instructions.');
    expect(await screen.findByText('Unpublished changes ·')).toBeInTheDocument();
  });

  it('on a 412 keeps the typed text, shows the server text and Keep mine saves again on the new version', async () => {
    await open('/loops/L-2');
    const user = userEvent.setup();
    const field = await box();
    await user.clear(field);
    await user.type(field, 'My version of the text.');
    addMockDraft('L-2', 'Their version of the text.');
    record('L-2').version += 1;
    await user.tab();
    const panel = await screen.findByRole('alert');
    expect(panel).toHaveTextContent('Their version of the text.');
    expect(field).toHaveValue('My version of the text.');
    expect(writesTo(':saveDraft')).toHaveLength(1);
    const first = writesTo(':saveDraft')[0];

    await user.click(within(panel).getByRole('button', { name: 'Keep mine' }));
    await waitFor(() => {
      expect(writesTo(':saveDraft')).toHaveLength(2);
    });
    const second = writesTo(':saveDraft')[1];
    expect(second?.ifMatch).toBe(`"${String(record('L-2').version - 1)}"`);
    expect(second?.ifMatch).not.toBe(first?.ifMatch);
    expect(second?.idempotencyKey).not.toBe(first?.idempotencyKey);
    expect((second?.body as { definition: { instructions: string } }).definition.instructions).toBe(
      'My version of the text.',
    );
    await waitFor(() => {
      expect(screen.queryByText('Their version of the text.')).toBeNull();
    });
    expect(field).toHaveValue('My version of the text.');
  });

  it('on a 412 Use theirs drops the typed text and sends nothing more', async () => {
    await open('/loops/L-2');
    const user = userEvent.setup();
    const field = await box();
    await user.clear(field);
    await user.type(field, 'My version of the text.');
    addMockDraft('L-2', 'Their version of the text.');
    record('L-2').version += 1;
    await user.tab();
    const panel = await screen.findByRole('alert');
    await user.click(within(panel).getByRole('button', { name: 'Use theirs' }));
    expect(field).toHaveValue('Their version of the text.');
    expect(screen.queryByRole('alert')).toBeNull();
    expect(writesTo(':saveDraft')).toHaveLength(1);
  });

  it("a refresh that brings another person's instructions does not let a save overwrite them", async () => {
    await open('/loops/L-2');
    const user = userEvent.setup();
    const field = await box();
    const original = record('L-2').version;
    await user.clear(field);
    await user.type(field, 'My version of the text.');
    // Another person saves a draft; a realtime refresh brings it in while the box is being edited.
    addMockDraft('L-2', 'Their version of the text.');
    record('L-2').version += 1;
    void queryClient.invalidateQueries({ queryKey: ['loops'] });
    await waitFor(() => {
      expect(screen.getAllByText('Unpublished changes ·').length).toBeGreaterThan(0);
    });
    expect(field).toHaveValue('My version of the text.');
    await user.tab();
    const panel = await screen.findByRole('alert');
    expect(panel).toHaveTextContent('Their version of the text.');
    expect(writesTo(':saveDraft')[0]?.ifMatch).toBe(`"${String(original)}"`);
    expect(writesTo(':saveDraft')).toHaveLength(1);
    expect(field).toHaveValue('My version of the text.');
  }, 20_000);

  it('saves again on the new version when only the loop moved and the text is as it was', async () => {
    await open('/loops/L-2');
    const user = userEvent.setup();
    const field = await box();
    await user.clear(field);
    await user.type(field, 'Changed by me.');
    record('L-2').version += 1;
    await user.tab();
    await waitFor(() => {
      expect(writesTo(':saveDraft')).toHaveLength(2);
    });
    expect(screen.queryByRole('alert')).toBeNull();
    expect(await screen.findByText('Saved to the draft')).toBeInTheDocument();
  });
});

describe('Review access and publish (C3, D7a, FR-06)', () => {
  it('shows what the version may do and publishes with the digest on screen', async () => {
    addMockDraft('L-2', 'A new draft.');
    await open('/loops/L-2');
    const user = userEvent.setup();
    await user.click(
      (await screen.findAllByRole('button', { name: 'Publish v2' }))[0] as HTMLElement,
    );
    const dialog = await screen.findByRole('dialog', { name: 'Review access' });
    expect(await within(dialog).findByText('Company data')).toBeInTheDocument();
    expect(within(dialog).getByText('Everything you can read')).toBeInTheDocument();
    expect(within(dialog).getByText('Open web')).toBeInTheDocument();
    expect(within(dialog).getByText('Yes')).toBeInTheDocument();
    expect(within(dialog).queryByText('Reads')).toBeNull();
    expect(within(dialog).queryByText('Web search')).toBeNull();
    expect(
      within(dialog).getAllByText(/Update customer in Revenue analytics/).length,
    ).toBeGreaterThan(0);
    expect(within(dialog).getByText('Apply automatically')).toBeInTheDocument();
    expect(within(dialog).getByText(/Suggests tasks/)).toBeInTheDocument();
    expect(within(dialog).queryByText('Publishing activates the loop.')).toBeNull();
    await user.click(within(dialog).getByRole('button', { name: 'Publish v2' }));
    await waitFor(() => {
      expect(writesTo('/loops/L-2:publish')).toHaveLength(1);
    });
    const write = writesTo('/loops/L-2:publish')[0];
    expect((write?.body as { access_digest: string }).access_digest).toMatch(/^[0-9a-f]{64}$/);
    expect(write?.ifMatch).toMatch(/^"\d+"$/);
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Review access' })).toBeNull();
    });
    await waitFor(() => {
      expect(screen.queryByText('Unpublished changes ·')).toBeNull();
    });
    expect(record('L-2').current).toBe(2);
  });

  it('shows the data classes a run would hold, and none while the open web is on (D9, D13)', async () => {
    addMockDraft('L-3', 'A new draft.');
    await open('/loops/L-3');
    const user = userEvent.setup();
    await user.click(
      (await screen.findAllByRole('button', { name: /^Publish v\d+$/ }))[0] as HTMLElement,
    );
    const dialog = await screen.findByRole('dialog', { name: 'Review access' });
    expect(await within(dialog).findByText('CRM personal data')).toBeInTheDocument();
    expect(within(dialog).getByText('Revenue')).toBeInTheDocument();
    expect(within(dialog).getByText('Open web')).toBeInTheDocument();
    expect(within(dialog).getByText('No')).toBeInTheDocument();
    // The module toolsets are not listed (every module is one); the tools are named, not coded.
    expect(within(dialog).getByText('Allowed tools')).toBeInTheDocument();
    expect(within(dialog).queryByText(/toolset/i)).toBeNull();
    expect(within(dialog).queryByText(/Tool:/)).toBeNull();
  });

  it('says that the first publish activates the loop', async () => {
    const draft = record('L-6');
    for (const v of draft.versions) {
      delete v.definition['template'];
      v.definition['class'] = 'agent';
      delete v.definition['machine'];
    }
    await open('/loops/L-6');
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Publish v1' }));
    const dialog = await screen.findByRole('dialog', { name: 'Review access' });
    expect(await within(dialog).findByText('Publishing activates the loop.')).toBeInTheDocument();
    await user.click(within(dialog).getByRole('button', { name: 'Publish v1' }));
    await waitFor(() => {
      expect(writesTo('/loops/L-6:publish')).toHaveLength(1);
    });
    await waitFor(() => {
      expect(record('L-6').status).toBe('active');
    });
  });

  it('reloads the access on access_changed and asks again', async () => {
    addMockDraft('L-2', 'A new draft.');
    await open('/loops/L-2');
    const user = userEvent.setup();
    await user.click(
      (await screen.findAllByRole('button', { name: 'Publish v2' }))[0] as HTMLElement,
    );
    const dialog = await screen.findByRole('dialog', { name: 'Review access' });
    await within(dialog).findByText('Company data');
    const draft = record('L-2').versions.find((v) => v.state === 'draft');
    if (!draft) throw new Error('no draft');
    draft.definition['writes'] = ['revenue.update_customer', 'notes.create'];
    await user.click(within(dialog).getByRole('button', { name: 'Publish v2' }));
    expect(await within(dialog).findByText(/changed since you opened this/)).toBeInTheDocument();
    expect((await within(dialog).findAllByText(/Create notes/)).length).toBeGreaterThan(0);
    expect(record('L-2').current).toBe(1);
    await user.click(within(dialog).getByRole('button', { name: 'Publish v2' }));
    await waitFor(() => {
      expect(writesTo('/loops/L-2:publish')).toHaveLength(2);
    });
    await waitFor(() => {
      expect(record('L-2').current).toBe(2);
    });
    const [first, second] = writesTo('/loops/L-2:publish');
    expect((first?.body as { access_digest: string }).access_digest).not.toBe(
      (second?.body as { access_digest: string }).access_digest,
    );
  });

  it('on a 412 on publish refetches and explains, leaving the action to the person', async () => {
    addMockDraft('L-2', 'A new draft.');
    await open('/loops/L-2');
    const user = userEvent.setup();
    await user.click(
      (await screen.findAllByRole('button', { name: 'Publish v2' }))[0] as HTMLElement,
    );
    const dialog = await screen.findByRole('dialog', { name: 'Review access' });
    await within(dialog).findByText('Company data');
    record('L-2').version += 1;
    await user.click(within(dialog).getByRole('button', { name: 'Publish v2' }));
    expect(await screen.findByText(/This loop changed/)).toBeInTheDocument();
    expect(record('L-2').current).toBe(1);
    expect(writesTo('/loops/L-2:publish')).toHaveLength(1);
  });
});

describe('versions, duplicate, edit and archive (C3)', () => {
  it('lists the versions and shows one read-only', async () => {
    addMockDraft('L-2', 'A draft nobody published.');
    await open('/loops/L-2');
    const user = userEvent.setup();
    await menu(user, 'Versions');
    const dialog = await screen.findByRole('dialog', { name: 'Versions' });
    const list = await within(dialog).findByRole('list', { name: 'Versions' });
    const rows = within(list).getAllByRole('listitem');
    expect(rows).toHaveLength(2);
    expect(rows[0]).toHaveTextContent('v2');
    expect(rows[0]).toHaveTextContent('Draft');
    expect(rows[1]).toHaveTextContent('v1');
    expect(rows[1]).toHaveTextContent('Published');
    await user.click(within(dialog).getByRole('button', { name: 'View version 2' }));
    expect(await within(dialog).findByLabelText('Instructions of this version')).toHaveTextContent(
      'A draft nobody published.',
    );
    await user.click(within(dialog).getByRole('button', { name: 'Back to versions' }));
    expect(await within(dialog).findByRole('list', { name: 'Versions' })).toBeInTheDocument();
  });

  it('a version shows no Reads row (D13)', async () => {
    await open('/loops/L-2');
    const user = userEvent.setup();
    await menu(user, 'Versions');
    const dialog = await screen.findByRole('dialog', { name: 'Versions' });
    await user.click(await within(dialog).findByRole('button', { name: 'View version 1' }));
    expect(await within(dialog).findByText('Writes')).toBeInTheDocument();
    expect(within(dialog).queryByText('Reads')).toBeNull();
  });

  it('Duplicate opens the loop dialog on this loop', async () => {
    await open('/loops/L-2');
    await menu(userEvent.setup(), 'Duplicate');
    const dialog = await screen.findByTestId('loop-dialog');
    expect(dialog).toHaveAttribute('data-mode', 'duplicate');
    expect(within(dialog).getByRole('textbox', { name: 'Name' })).toHaveValue(
      'Copy of Enrich paying customers',
    );
  });

  it('Edit opens the loop dialog on this loop', async () => {
    await open('/loops/L-2');
    await menu(userEvent.setup(), 'Edit');
    expect(await screen.findByTestId('loop-dialog')).toHaveAttribute('data-mode', 'edit');
  });

  it('Archive asks first, archives and selects the next loop', async () => {
    const { router } = await open('/loops/L-2');
    const user = userEvent.setup();
    await menu(user, 'Archive');
    const dialog = await screen.findByRole('dialog', { name: 'Archive this loop' });
    expect(writesTo(':archive')).toHaveLength(0);
    await user.click(within(dialog).getByRole('button', { name: 'Archive loop' }));
    await waitFor(() => {
      expect(writesTo('/loops/L-2:archive')).toHaveLength(1);
    });
    expect(writesTo('/loops/L-2:archive')[0]?.ifMatch).toMatch(/^"\d+"$/);
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/loops\/L-\d+$/);
      expect(router.state.location.pathname).not.toBe('/loops/L-2');
    });
    const nav = await screen.findByRole('navigation', { name: 'Loops' });
    await waitFor(() => {
      expect(within(nav).queryByRole('link', { name: /Enrich paying customers/ })).toBeNull();
    });
  });

  it('Cancel on the archive question changes nothing', async () => {
    await open('/loops/L-2');
    const user = userEvent.setup();
    await menu(user, 'Archive');
    const dialog = await screen.findByRole('dialog', { name: 'Archive this loop' });
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    expect(writesTo(':archive')).toHaveLength(0);
    expect(record('L-2').status).toBe('active');
  });
});
