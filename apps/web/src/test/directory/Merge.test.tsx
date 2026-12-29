import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { beforeEach, describe, expect, it } from 'vitest';
import { forceMockMergeRefusal, resetMockDirectory } from '@/mocks/directory';
import { resetMockPlugins, setMockPluginState } from '@/mocks/plugins';
import { runAxe } from '../axe';
import { open, server, setupCrmWorld } from '../crm/harness';

setupCrmWorld();

/** The merges sent: the record that stays, and the body. */
let sent: { into: string; body: unknown; key: string | null }[] = [];
beforeEach(() => {
  resetMockDirectory();
  resetMockPlugins();
  setMockPluginState('crm', 'disabled');
  sent = [];
  server.events.removeAllListeners();
  server.events.on('request:start', ({ request }) => {
    const into = /\/directory\/([CP]-\d+):merge$/.exec(new URL(request.url).pathname)?.[1];
    if (into === undefined) return;
    const key = request.headers.get('Idempotency-Key');
    void request
      .clone()
      .json()
      .then((body: unknown) => sent.push({ into, body, key }));
  });
});

/** The panel of `ref` over Home, and the merge dialog of its first possible duplicate. */
async function review(ref = 'P-214', other = 'P-301') {
  const user = userEvent.setup();
  const app = await open(`/?peek=${ref}`);
  await user.click(await screen.findByRole('button', { name: `Review merge with ${other}` }));
  const dialog = await screen.findByRole('dialog', { name: `Merge ${other} into ${ref}?` });
  await within(dialog).findByRole('radiogroup', { name: 'Record that survives' });
  return { ...app, user, dialog: within(dialog), element: dialog };
}

type Dialog = Awaited<ReturnType<typeof review>>['dialog'];
const group = (dialog: Dialog, name: string) => within(dialog.getByRole('radiogroup', { name }));
const choices = (dialog: Dialog, name: string) =>
  group(dialog, name)
    .getAllByRole<HTMLInputElement>('radio')
    .map((radio) => [radio.closest('label')?.textContent, radio.checked]);

describe('the merge dialog', { timeout: 20_000 }, () => {
  it('shows both records, both names and both addresses, with the open one chosen', async () => {
    const { dialog, element } = await review();
    expect(choices(dialog, 'Record that survives')).toEqual([
      ['P-214 Maya Okafor CRM, Web Analytics, Meetings', true],
      ['P-301 Maya Okafor Web Analytics', false],
    ]);
    expect(choices(dialog, 'Name')).toEqual([
      ['Maya Okafor from P-214', true],
      ['Maya Okafor from P-301', false],
    ]);
    expect(choices(dialog, 'Primary email')).toEqual([
      ['maya.okafor@northwind.example from P-214', true],
      ['maya.o@mailbox.example from P-301', false],
    ]);
    expect(
      dialog.getByText('The email you do not choose stays as another identifier.'),
    ).toBeVisible();
    expect(dialog.getByText('Only admins can merge. You can undo for 90 days.')).toBeVisible();
    expect(await runAxe(element)).toEqual([]);
  });

  it('merges into the open record: one request, both read again, the panel stays', async () => {
    const { dialog, user, router } = await review();
    await user.click(group(dialog, 'Primary email').getByLabelText(/from P-301/));
    await user.click(dialog.getByRole('button', { name: 'Merge' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: /Merge P-301/ })).toBeNull();
    });
    expect(sent).toMatchObject([
      {
        into: 'P-214',
        body: { from: 'P-301', choices: { display_name: 'into', primary_email: 'from' } },
      },
    ]);
    expect(
      await screen.findByText('P-301 was merged into P-214. You can undo for 90 days.'),
    ).toBeVisible();
    const panel = within(screen.getByRole('dialog', { name: 'Maya Okafor' }));
    const merges = within(await panel.findByRole('region', { name: 'Merges' }));
    expect(await merges.findByText('P-301')).toBeVisible();
    expect(panel.getByRole('region', { name: 'Possible duplicates' })).toHaveTextContent('None');
    expect(router.state.location.search).toMatchObject({ peek: 'P-214' });
  });

  it('sends the same choices the other way round with the other survivor, and moves there', async () => {
    const { dialog, user, router } = await review();
    await user.click(group(dialog, 'Record that survives').getByLabelText(/^P-301/));
    // The question follows the choice.
    expect(await screen.findByRole('dialog', { name: 'Merge P-214 into P-301?' })).toBeVisible();
    await user.click(group(dialog, 'Name').getByLabelText(/from P-301/));
    await user.click(dialog.getByRole('button', { name: 'Merge' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ peek: 'P-301' });
    });
    expect(sent).toMatchObject([
      {
        into: 'P-301',
        body: { from: 'P-214', choices: { display_name: 'into', primary_email: 'from' } },
      },
    ]);
    expect(
      await screen.findByText('P-214 was merged into P-301. You can undo for 90 days.'),
    ).toBeVisible();
    const panel = within(await screen.findByRole('dialog', { name: 'Maya Okafor' }));
    expect(await panel.findByRole('region', { name: 'Merges' })).toHaveTextContent('P-214');
  });

  it('merges, undoes, and offers the duplicate again', async () => {
    const { dialog, user } = await review();
    await user.click(dialog.getByRole('button', { name: 'Merge' }));
    const merges = within(await screen.findByRole('region', { name: 'Merges' }));
    await merges.findByText('P-301');
    const [undo] = merges.getAllByRole('button', { name: /^Undo/ });
    await user.click(undo as HTMLElement);
    const ask = within(await screen.findByRole('dialog', { name: 'Undo this merge?' }));
    await user.click(ask.getByRole('button', { name: 'Undo merge' }));
    expect(await screen.findByRole('button', { name: 'Review merge with P-301' })).toBeVisible();
    expect(merges.queryByText('P-301')).toBeNull();
  });

  it.each([
    ['status', /already merged or is in the trash/],
    ['project', /different projects/],
    ['acl_mismatch', /visible to different people/],
    ['project_archived', /archived/],
    ['something_new', /^Could not merge\. Try again\.$/],
  ])('stays open and says why on %s; the retry has a key of its own', async (reason, text) => {
    const { dialog, user } = await review();
    forceMockMergeRefusal(reason);
    await user.click(dialog.getByRole('button', { name: 'Merge' }));
    const alert = await dialog.findByRole('alert');
    expect(alert).toHaveTextContent(text);
    expect(alert).not.toHaveTextContent(/_/);
    expect(screen.queryByText(/^P-301 was merged into P-214/)).toBeNull();
    await user.click(group(dialog, 'Name').getByLabelText(/from P-301/));
    await user.click(dialog.getByRole('button', { name: 'Merge' }));
    await waitFor(() => {
      expect(sent).toHaveLength(2);
    });
    expect(sent[0]?.key).toBeTruthy();
    expect(sent[1]?.key).not.toBe(sent[0]?.key);
  });

  it('asks only for the name of an organization', async () => {
    const other = {
      ref: 'C-90',
      id: '0198a000-0000-7000-8000-0000000000ab',
      kind: 'organization',
      status: 'active',
      name: 'Northwind Trading GmbH',
      identifiers: [],
      attributes: [],
      sections: [],
      known_to: [{ plugin: 'meetings', name: 'Meetings', state: 'enabled' }],
      relations: [],
      people: [],
      accounts: [],
      merges: [],
      candidates: [],
      can_merge: true,
    };
    const mine = { ...other, ref: 'C-12', name: 'Northwind Trading' };
    server.use(
      http.get('/api/v1/directory/C-12', () =>
        HttpResponse.json({
          ...mine,
          candidates: [{ ref: 'C-90', name: other.name, evidence: ['same_name'] }],
        }),
      ),
      http.get('/api/v1/directory/C-90', () => HttpResponse.json(other)),
      http.post('/api/v1/directory/C-12\\:merge', () =>
        HttpResponse.json({
          from_ref: 'C-90',
          into_ref: 'C-12',
          merge_id: 'm',
          undo_until: '2027-03-29T00:00:00Z',
        }),
      ),
    );
    const { dialog, user } = await review('C-12', 'C-90');
    expect(dialog.queryByRole('radiogroup', { name: 'Primary email' })).toBeNull();
    await user.click(group(dialog, 'Name').getByLabelText(/from C-90/));
    await user.click(dialog.getByRole('button', { name: 'Merge' }));
    await waitFor(() => {
      expect(sent).toMatchObject([
        { into: 'C-12', body: { from: 'C-90', choices: { name: 'from' } } },
      ]);
    });
  });

  /** Changes what the server answers for one of the two records. */
  const change = (ref: string, over: object) => {
    server.use(
      http.get(`/api/v1/directory/${ref}`, async ({ request }) => {
        const real = (await (await fetch(request.url.replace(ref, 'P-233'))).json()) as object;
        return HttpResponse.json({ ...real, ref, identifiers: [], ...over });
      }),
    );
  };
  const duplicate = { ref: 'P-301', name: null, evidence: ['same_email_match_key'] };
  const sentBodies = () => sent.map(({ into, body }) => ({ into, body }));

  it.each([
    ['the one that stays', 'P-214', { from: 'P-301', choices: { display_name: 'into' } }],
    ['the one that goes', 'P-301', { from: 'P-214', choices: { display_name: 'from' } }],
  ])('keeps the only name when it is of %s, and asks nothing', async (_, into, body) => {
    change('P-301', { name: null });
    const { dialog, user, element } = await review();
    expect(dialog.queryByRole('radiogroup', { name: 'Name' })).toBeNull();
    expect(dialog.getByRole('heading', { name: 'Name' }).parentElement).toHaveTextContent(
      'NameMaya Okafor from P-214',
    );
    expect(await runAxe(element)).toEqual([]);
    await user.click(group(dialog, 'Record that survives').getByLabelText(new RegExp(`^${into}`)));
    await user.click(dialog.getByRole('button', { name: 'Merge' }));
    await waitFor(() => {
      expect(sentBodies()).toEqual([{ into, body }]);
    });
  });

  it('keeps the only name when the open record has none', async () => {
    change('P-214', { name: null, candidates: [duplicate], can_merge: true });
    change('P-301', { name: 'Maya Okafor' });
    const { dialog, user } = await review();
    expect(dialog.getByRole('heading', { name: 'Name' }).parentElement).toHaveTextContent(
      'NameMaya Okafor from P-301',
    );
    await user.click(dialog.getByRole('button', { name: 'Merge' }));
    await waitFor(() => {
      expect(sentBodies()).toEqual([
        { into: 'P-214', body: { from: 'P-301', choices: { display_name: 'from' } } },
      ]);
    });
  });

  it('chooses no name for the reader when one is hidden', async () => {
    change('P-301', { name: null, name_hidden: { needs: ['crm.pii'] } });
    const { dialog, user } = await review();
    expect(dialog.queryByText('Name')).toBeNull();
    // Nor between an address and nothing: the server keeps the only address by itself.
    expect(dialog.queryByText('Primary email')).toBeNull();
    await user.click(dialog.getByRole('button', { name: 'Merge' }));
    await waitFor(() => {
      expect(sentBodies()).toEqual([{ into: 'P-214', body: { from: 'P-301' } }]);
    });
  });

  it('says that the other record could not be read, and reads it again on Retry', async () => {
    server.use(
      http.get(
        '/api/v1/directory/P-301',
        () => HttpResponse.json({ title: 'x', status: 400, code: 'x' }, { status: 400 }),
        { once: true },
      ),
    );
    const user = userEvent.setup();
    await open('/?peek=P-214');
    await user.click(await screen.findByRole('button', { name: 'Review merge with P-301' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Merge P-301 into P-214?' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent('Could not load P-301.');
    expect(dialog.queryByRole('button', { name: 'Merge' })).toBeNull();
    await user.click(dialog.getByRole('button', { name: 'Retry' }));
    expect(await dialog.findByRole('radiogroup', { name: 'Name' })).toBeVisible();
  });

  it('closes with Esc and Cancel without a request, and the panel stays', async () => {
    const { user, router } = await review();
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: /^Merge/ })).toBeNull();
    });
    // Closing the drawer would take a moment.
    await act(() => new Promise((resolve) => setTimeout(resolve, 50)));
    expect(router.state.location.search).toMatchObject({ peek: 'P-214' });
    await user.click(await screen.findByRole('button', { name: 'Review merge with P-301' }));
    await user.click(await screen.findByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: /^Merge/ })).toBeNull();
    });
    expect(sent).toEqual([]);
  });

  it('is not there for a member', async () => {
    await open('/?peek=P-214', { user: 1 });
    expect(await screen.findByText('Only admins can merge or undo merges.')).toBeVisible();
    expect(screen.queryByRole('button', { name: /Review merge|Undo/ })).toBeNull();
  });
});

describe('an administrator without the right to change the record', () => {
  it('sees the duplicate, but no button', async () => {
    server.use(
      http.get('/api/v1/directory/P-214', async ({ request }) => {
        const real = (await (await fetch(request.url.replace('P-214', 'P-301'))).json()) as object;
        return HttpResponse.json({ ...real, ref: 'P-214', can_merge: false });
      }),
    );
    await open('/?peek=P-214');
    expect(await screen.findByRole('region', { name: 'Possible duplicates' })).toBeVisible();
    await act(() => Promise.resolve());
    expect(screen.queryByRole('button', { name: /Review merge/ })).toBeNull();
  });
});
