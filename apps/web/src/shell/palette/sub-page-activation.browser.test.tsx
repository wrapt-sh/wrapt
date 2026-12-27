import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderLinks } from '@/test/render-links';
import { useCommand } from './commands-store';
import { usePaletteStore } from './store';

beforeEach(() => {
  localStorage.clear();
  usePaletteStore.setState({ open: false, invoker: null });
});

async function openPalette(Page: () => null | React.JSX.Element) {
  const user = userEvent.setup();
  await renderLinks(Page, { services: createFixtureServices({ role: 'admin' }) });
  await user.keyboard('{Control>}k{/Control}');
  const box = await screen.findByRole('combobox', { name: 'Search or run a command' });
  await waitFor(() => {
    expect(box).toHaveFocus();
  });
  return { user, box };
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 100));
const crumbs = () => screen.queryByRole('navigation', { name: 'Palette path' })?.textContent;

describe('activation is bound to the page its row belongs to', () => {
  it('runs nothing when the page was cut at activation and a parent page has a command with the same id', async () => {
    const parentLevel = vi.fn();
    const subLevel = vi.fn();
    let subOn = true;
    function Page() {
      useCommand({
        id: 'probe.parent',
        title: 'Probe parent…',
        children: () => [
          { id: 'probe.dup', title: 'Parent level action', run: parentLevel },
          {
            id: 'probe.sub',
            title: 'Probe sub…',
            when: () => subOn,
            children: () => [{ id: 'probe.dup', title: 'Sub level action', run: subLevel }],
          },
        ],
      });
      return null;
    }
    const { user, box } = await openPalette(Page);
    await user.type(box, '>probe parent');
    await screen.findByRole('option', { name: /Probe parent/ });
    await user.keyboard('{Enter}');
    await screen.findByRole('option', { name: /Probe sub/ });
    await user.type(box, 'sub');
    await waitFor(() => {
      expect(screen.queryByRole('option', { name: /Parent level action/ })).toBeNull();
    });
    await user.keyboard('{Enter}');
    await screen.findByRole('option', { name: /Sub level action/ });
    subOn = false; // the sub page's parent stops being offered, without a host render
    await user.keyboard('{Enter}');
    await settle();
    expect(parentLevel).not.toHaveBeenCalled();
    expect(subLevel).not.toHaveBeenCalled();
    expect(screen.getByRole('alert')).toHaveTextContent('No longer available');
  });

  it('opens no page and keeps the model in step with the stack after a cut at activation', async () => {
    let subOn = true;
    function Page() {
      useCommand({
        id: 'probe.parent',
        title: 'Probe parent…',
        children: () => [
          {
            id: 'probe.dup',
            title: 'Parent dup…',
            children: () => [{ id: 'probe.p1', title: 'From parent dup', run: () => undefined }],
          },
          {
            id: 'probe.sub',
            title: 'Probe sub…',
            when: () => subOn,
            children: () => [
              {
                id: 'probe.dup',
                title: 'Sub dup…',
                children: () => [{ id: 'probe.s1', title: 'From sub dup', run: () => undefined }],
              },
            ],
          },
        ],
      });
      return null;
    }
    const { user, box } = await openPalette(Page);
    await user.type(box, '>probe parent');
    await screen.findByRole('option', { name: /Probe parent/ });
    await user.keyboard('{Enter}');
    await user.type(box, 'sub');
    await waitFor(() => {
      expect(screen.queryByRole('option', { name: /Parent dup/ })).toBeNull();
    });
    await user.keyboard('{Enter}');
    await screen.findByRole('option', { name: /Sub dup/ });
    await user.type(box, 'dup');
    subOn = false;
    await user.keyboard('{Enter}');
    await settle();
    expect(screen.queryByRole('option', { name: /From (parent|sub) dup/ })).toBeNull();
    expect(crumbs()).toBe('Commands›Probe parent');
    expect(box).toHaveValue('sub'); // the query of the page that was cut comes back
    expect(screen.getByRole('alert')).toHaveTextContent('No longer available');
    // Backspace on an empty input pops to the root: model and stack are in step.
    await user.clear(box);
    await user.keyboard('{Backspace}');
    await waitFor(() => {
      expect(crumbs()).toBeUndefined();
    });
  });
});

describe('the alert follows the page', () => {
  it('is cleared when Backspace pops to a page that did not fail', async () => {
    function Page() {
      useCommand({
        id: 'probe.parent',
        title: 'Probe parent…',
        children: () => [
          {
            id: 'probe.bad',
            title: 'Probe bad',
            run: () => {
              throw new Error('kaboom');
            },
          },
        ],
      });
      return null;
    }
    const { user, box } = await openPalette(Page);
    await user.type(box, '>probe parent');
    await screen.findByRole('option', { name: /Probe parent/ });
    await user.keyboard('{Enter}');
    await screen.findByRole('option', { name: /Probe bad/ });
    await user.keyboard('{Enter}');
    expect(await screen.findByRole('alert')).toHaveTextContent('Probe bad: kaboom');
    await user.keyboard('{Backspace}');
    await waitFor(() => {
      expect(crumbs()).toBeUndefined();
    });
    expect(screen.getByRole('alert')).toHaveTextContent('');
  });
});
