import { cleanup, configure, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { mockNotes } from '@/mocks/notes';
import { open, setupNotesWorld } from './harness';

/*
 * The page bar, the page menu and the Agent edits panel (WK2b E1, E7; UI5 B1). The editor mounts in these tests too; none of them types into it.
 */
setupNotesWorld();
beforeAll(() => {
  // The first test of a file loads the editor chunk, and the machine may be busy.
  configure({ asyncUtilTimeout: 5000 });
  vi.setConfig({ testTimeout: 15_000 });
});

const writes = () => mockNotes.writes;
const lastWrite = () => writes().at(-1);

describe('the header and breadcrumbs (WK2b E1)', () => {
  it('links the space, every ancestor and the page, with no Notes root', async () => {
    await open('/notes/N-3');
    const nav = await screen.findByRole('navigation', { name: 'Breadcrumbs' });
    const links = within(nav).getAllByRole('link');
    expect(links.map((a) => a.textContent)).toEqual([
      'Product',
      'Product handbook',
      'Roadmap',
      'Q4 plan',
    ]);
    expect(links[1]).toHaveAttribute('href', '/notes/N-1');
    expect(links[2]).toHaveAttribute('href', '/notes/N-2');
    expect(links[3]).toHaveAttribute('aria-current', 'page');
  });
});

describe('the page menu and the agent policy (WK2b E1)', () => {
  const openMenu = async (user: ReturnType<typeof userEvent.setup>) => {
    await user.click(await screen.findByRole('button', { name: 'Page menu' }));
  };

  it('offers Direct, Review and Read-only with the effective policy and an inherit choice', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await openMenu(user);
    expect(await screen.findByRole('menuitem', { name: 'Rename' })).toBeVisible();
    expect(screen.getByRole('menuitem', { name: 'Move to trash' })).toBeVisible();
    expect(screen.getByRole('menuitemradio', { name: 'Direct' })).toBeVisible();
    expect(screen.getByRole('menuitemradio', { name: 'Review' })).toBeVisible();
    expect(screen.getByRole('menuitemradio', { name: 'Read-only' })).toBeVisible();
    // The page inherits: the space's policy is the effective one.
    expect(screen.getByRole('menuitemradio', { name: 'Inherit (Direct)' })).toBeChecked();
    expect(screen.getByText('Effective: Direct')).toBeVisible();
  });

  it('sets the policy with a merge patch and clears it with null', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await openMenu(user);
    await user.click(await screen.findByRole('menuitemradio', { name: 'Review' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        method: 'PATCH',
        path: '/api/v1/notes/N-4',
        body: { agent_policy: 'review' },
      });
    });
    await openMenu(user);
    expect(await screen.findByRole('menuitemradio', { name: 'Review' })).toBeChecked();
    // Inheriting would give the space's policy, not the page's own.
    expect(screen.getByRole('menuitemradio', { name: 'Inherit (Direct)' })).toBeVisible();
    expect(screen.getByText('Effective: Review')).toBeVisible();
    await user.click(await screen.findByRole('menuitemradio', { name: /^Inherit/ }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ body: { agent_policy: null } });
    });
  });

  it("rolls the policy back and shows the server's detail when it is refused", async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await screen.findByRole('textbox', { name: 'Page title' });
    mockNotes.failWrites = { status: 403, times: 1, detail: 'Only space admins set the policy.' };
    await openMenu(user);
    await user.click(await screen.findByRole('menuitemradio', { name: 'Read-only' }));
    expect(await screen.findByText('Only space admins set the policy.')).toBeInTheDocument();
    await openMenu(user);
    expect(await screen.findByRole('menuitemradio', { name: 'Inherit (Direct)' })).toBeChecked();
  });

  it('disables the page actions for a reader', async () => {
    const user = userEvent.setup();
    await open('/notes/N-11', { user: 1 });
    await openMenu(user);
    expect(await screen.findByRole('menuitem', { name: 'Rename' })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
    expect(screen.getByRole('menuitemradio', { name: 'Review' })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
  });
});

describe('the page bar (UI5 B1)', () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('reads the access of the space: Workspace, Restricted or Private', async () => {
    await open('/notes/N-4');
    expect(await screen.findByRole('button', { name: /Workspace/ })).toBeVisible();
    cleanup();
    await open('/notes/N-12');
    expect(await screen.findByRole('button', { name: /Restricted/ })).toBeVisible();
    cleanup();
    await open('/notes/N-13');
    expect(await screen.findByRole('button', { name: /Private/ })).toBeVisible();
  });

  it('opens the Share dialog from the access button, with who can open the page', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await user.click(await screen.findByRole('button', { name: /Workspace/ }));
    const dialog = await screen.findByRole('dialog', { name: 'Share “Pricing page copy”' });
    expect(await within(dialog).findByText('Everyone in the project')).toBeVisible();
  });

  it('shows "Edited" with a relative time and the names in its title, never ids', async () => {
    vi.useFakeTimers({ toFake: ['Date'] });
    vi.setSystemTime(new Date(Date.UTC(2026, 9, 26, 12, 0, 0)));
    await open('/notes/N-5');
    const edited = await screen.findByText(/^Edited 2 days ago$/);
    await waitFor(() => {
      expect(edited.getAttribute('title')).toMatch(/Tom Becker/);
    });
    expect(edited.getAttribute('title')).not.toMatch(/0192f3a0/);
  });

  it('copies the link to the page and announces it', async () => {
    const user = userEvent.setup();
    const writeText = vi.fn(() => Promise.resolve());
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    await open('/notes/N-4');
    await user.click(await screen.findByRole('button', { name: 'Copy link to N-4' }));
    expect(writeText).toHaveBeenCalledWith(`${window.location.origin}/notes/N-4`);
    expect(await screen.findByText('Link copied')).toBeVisible();
  });

  it('opens the Share dialog from Share, with a Copy link button', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await user.click(await screen.findByRole('button', { name: 'Share' }));
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByRole('button', { name: 'Copy link' })).toBeVisible();
  });

  it('lists Copy link, Export Markdown and Agent edits in the page menu', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await user.click(await screen.findByRole('button', { name: 'Page menu' }));
    expect(await screen.findByRole('menuitem', { name: 'Copy link' })).toBeVisible();
    expect(screen.getByRole('menuitem', { name: 'Export Markdown' })).toBeVisible();
    expect(await screen.findByRole('menuitem', { name: /^Agent edits/ })).toBeVisible();
  });

  it('exports Markdown from /notes/N-4/export', async () => {
    const user = userEvent.setup();
    const click = vi
      .spyOn(HTMLAnchorElement.prototype, 'click')
      .mockImplementation(() => undefined);
    await open('/notes/N-4');
    await user.click(await screen.findByRole('button', { name: 'Page menu' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Export Markdown' }));
    expect(click).toHaveBeenCalled();
    const anchor = click.mock.contexts[0] as HTMLAnchorElement;
    expect(anchor.getAttribute('href')).toBe('/api/v1/notes/N-4/export');
  });

  it('hides the save indicator text while Saved', async () => {
    await open('/notes/N-4');
    const saved = await screen.findByText('Saved', undefined, { timeout: 5000 });
    expect(saved.closest('[data-slot="save-indicator"]')).toHaveClass('sr-only');
  });
});

describe('the Agent edits panel (UI5 D11, WK2b E7)', () => {
  const openEdits = async (user: ReturnType<typeof userEvent.setup>) => {
    await user.click(await screen.findByRole('button', { name: 'Page menu' }));
    await user.click(await screen.findByRole('menuitem', { name: /^Agent edits/ }));
  };

  it('has no Comments toggle; the page menu opens the panel and the close button closes it', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await screen.findByRole('button', { name: 'Page menu' });
    expect(screen.queryByRole('button', { name: 'Comments' })).toBeNull();
    expect(screen.queryByRole('complementary', { name: 'Page sidebar' })).toBeNull();
    await openEdits(user);
    const panel = await screen.findByRole('complementary', { name: 'Page sidebar' });
    expect(await screen.findByRole('region', { name: 'Proposed edits' })).toBeVisible();
    await user.click(within(panel).getByRole('button', { name: 'Close panel' }));
    expect(screen.queryByRole('complementary', { name: 'Page sidebar' })).toBeNull();
  });

  it('closes on Escape', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await openEdits(user);
    const panel = await screen.findByRole('complementary', { name: 'Page sidebar' });
    within(panel).getByRole('button', { name: 'Close panel' }).focus();
    await user.keyboard('{Escape}');
    expect(screen.queryByRole('complementary', { name: 'Page sidebar' })).toBeNull();
  });

  it('keeps the choice while moving to another page in this tab', async () => {
    const user = userEvent.setup();
    const { router } = await open('/notes/N-4');
    await openEdits(user);
    await screen.findByRole('region', { name: 'Proposed edits' });
    await router.navigate({ to: '/notes/$key', params: { key: 'N-5' } });
    await waitFor(() => {
      expect(screen.getByRole('navigation', { name: 'Breadcrumbs' })).toHaveTextContent(
        /Release process/,
      );
    });
    expect(await screen.findByRole('complementary', { name: 'Page sidebar' })).toBeVisible();
  });
});
