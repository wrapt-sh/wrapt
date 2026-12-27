import { configure, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { mockLinks, mockLinkItem } from '@/mocks/links';
import { mockNotes, seedMirrorNotes } from '@/mocks/notes';
import { open, setupNotesWorld } from './harness';

/*
 * The page column (UI5 B2): hover tools, the title field, the quiet meta line with the attached
 * chips and the backlinks toggle. It replaces the Properties table and the "Linked from" footer.
 */
setupNotesWorld();
beforeAll(() => {
  configure({ asyncUtilTimeout: 5000 });
  vi.setConfig({ testTimeout: 15_000 });
});

const lastWrite = () => mockNotes.writes.at(-1);
const meta = () => screen.findByRole('group', { name: 'Page meta' });

describe('the page column and its tools', () => {
  it('shows Attach to… and Add comment, and Add icon only without an icon', async () => {
    await open('/notes/N-4'); // has an icon
    const tools = await screen.findByRole('group', { name: 'Page tools' });
    expect(within(tools).getByRole('button', { name: 'Attach to…' })).toBeInTheDocument();
    expect(within(tools).getByRole('button', { name: 'Add comment' })).toBeInTheDocument();
    expect(within(tools).queryByRole('button', { name: 'Add icon' })).toBeNull();
  });

  it('offers Add icon on a page without an icon', async () => {
    await open('/notes/N-5');
    const tools = await screen.findByRole('group', { name: 'Page tools' });
    expect(within(tools).getByRole('button', { name: 'Add icon' })).toBeInTheDocument();
  });

  it('has no Properties table and no "Linked from" heading', async () => {
    await open('/notes/N-4');
    await screen.findByRole('textbox', { name: 'Page title' });
    expect(screen.queryByRole('group', { name: 'Properties' })).toBeNull();
    expect(screen.queryByRole('heading', { name: 'Linked from' })).toBeNull();
  });

  it('leaves a reader only Add comment', async () => {
    await open('/notes/N-11', { user: 1 });
    const tools = await screen.findByRole('group', { name: 'Page tools' });
    expect(
      within(tools)
        .getAllByRole('button')
        .map((b) => b.textContent),
    ).toEqual(['Add comment']);
  });
});

describe('the title (UI5 D9)', () => {
  it('is empty with the placeholder "New page" for an Untitled page', async () => {
    seedMirrorNotes();
    await open('/notes/N-15');
    const title = await screen.findByRole('textbox', { name: 'Page title' });
    expect(title).toHaveValue('');
    expect(title).toHaveAttribute('placeholder', 'New page');
  });

  it('saves "Untitled" when the title is cleared', async () => {
    const user = userEvent.setup();
    await open('/notes/N-5');
    const title = await screen.findByRole('textbox', { name: 'Page title' });
    await user.clear(title);
    await user.tab();
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ method: 'PATCH', body: { title: 'Untitled' } });
    });
  });

  it('is a wrapping textarea, so a long title is never cut', async () => {
    seedMirrorNotes();
    await open('/notes/N-14');
    const title = await screen.findByRole('textbox', { name: 'Page title' });
    expect(title.tagName).toBe('TEXTAREA');
    expect(title).toHaveAttribute('rows', '1');
    expect(title).toHaveValue('Wrapt: thread VMs and shared accounts');
  });

  it('saves on Enter without a newline, and flattens pasted newlines', async () => {
    const user = userEvent.setup();
    await open('/notes/N-5');
    const title = await screen.findByRole('textbox', { name: 'Page title' });
    await user.clear(title);
    await user.click(title);
    await user.paste('First line\nsecond line');
    expect(title).toHaveValue('First line second line');
    await user.keyboard('{Enter}');
    expect(title).toHaveValue('First line second line');
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        method: 'PATCH',
        body: { title: 'First line second line' },
      });
    });
  });

  it('does not write when an Untitled page stays empty', async () => {
    seedMirrorNotes();
    const user = userEvent.setup();
    await open('/notes/N-15');
    const title = await screen.findByRole('textbox', { name: 'Page title' });
    await user.click(title);
    await user.tab();
    expect(mockNotes.writes.filter((w) => w.method === 'PATCH')).toHaveLength(0);
  });
});

describe('the meta line (NTS-FR-70, UI5 B2)', () => {
  it('is absent with no attachments and no backlinks', async () => {
    await open('/notes/N-5');
    await screen.findByRole('textbox', { name: 'Page title' });
    expect(screen.queryByRole('group', { name: 'Page meta' })).toBeNull();
  });

  it('shows "Attached to" with the chips and detach buttons', async () => {
    seedMirrorNotes();
    await open('/notes/N-14');
    const line = await meta();
    expect(within(line).getByText('Attached to')).toBeVisible();
    expect(await within(line).findByText(/T-209/)).toBeVisible();
    expect(within(line).getByText(/T-212/)).toBeVisible();
    expect(within(line).getByRole('button', { name: 'Detach T-209' })).toBeVisible();
  });

  it('toggles the backlink chips with aria-expanded', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    const toggle = await screen.findByRole('button', { name: /backlinks$/ });
    expect(toggle).toHaveTextContent('5 backlinks');
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    await user.click(toggle);
    expect(toggle).toHaveAttribute('aria-expanded', 'true');
    const list = await screen.findByRole('list', { name: 'Backlinks' });
    expect(within(list).getAllByRole('link').length).toBe(5);
    await user.click(toggle);
    expect(screen.queryByRole('list', { name: 'Backlinks' })).toBeNull();
  });

  it('says "1 backlink" for one', async () => {
    mockLinks.incoming.set('N-5', [mockLinkItem('T-205', 'mentions')]);
    await open('/notes/N-5');
    expect(await screen.findByRole('button', { name: '1 backlink' })).toBeVisible();
  });

  it('attaches through the ref search and detaches with the cross', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await user.click(await screen.findByRole('button', { name: 'Attach to…' }));
    const search = await screen.findByRole('combobox', { name: 'Search for a ref' });
    await user.type(search, 'annual billing');
    await user.click(await screen.findByRole('option', { name: /T-218/ }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        method: 'POST',
        path: '/api/v1/notes/N-4:attach',
        body: { target: 'T-218' },
      });
    });
    expect(await within(await meta()).findByText(/T-218/)).toBeVisible();
    await user.click(within(await meta()).getByRole('button', { name: 'Detach T-218' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        path: '/api/v1/notes/N-4:detach',
        body: { target: 'T-218' },
      });
    });
    await waitFor(() => {
      expect(
        within(screen.getByRole('group', { name: 'Page meta' })).queryByText(/T-218/),
      ).toBeNull();
    });
  });

  it('shows the server detail when attaching is refused', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    mockNotes.failWrites = { status: 403, times: 1, detail: 'You cannot attach this page.' };
    await user.click(await screen.findByRole('button', { name: 'Attach to…' }));
    await user.type(
      await screen.findByRole('combobox', { name: 'Search for a ref' }),
      'annual billing',
    );
    await user.click(await screen.findByRole('option', { name: /T-218/ }));
    expect(await screen.findByText('You cannot attach this page.')).toBeInTheDocument();
  });

  it('shows the chips without the detach crosses on a read-only page', async () => {
    mockNotes.notes.get('N-11')?.attached.push('T-1');
    await open('/notes/N-11', { user: 1 });
    const line = await meta();
    expect(await within(line).findByText(/T-1/)).toBeVisible();
    expect(within(line).queryByRole('button', { name: /^Detach/ })).toBeNull();
  });
});
