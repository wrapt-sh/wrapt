import { fireEvent, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderLinks } from '@/test/render-links';
import { usePeekInvokerStore } from '../peek/invoker-store';
import { EntityLink } from './EntityLink';

function Page() {
  return (
    <div>
      <EntityLink refId="T-205">Open T-205</EntityLink>
      <EntityLink refId="L-3/run-42">Run 42</EntityLink>
      <EntityLink refId="T-205#u-311">Task fragment</EntityLink>
      <EntityLink refId="stripe:acme:cus_123">Customer</EntityLink>
    </div>
  );
}

const render = () => renderLinks(Page, { services: createFixtureServices({ role: 'admin' }) });
const peek = (router: Awaited<ReturnType<typeof render>>['router']) =>
  (router.state.location.search as { peek?: string }).peek;

beforeEach(() => {
  usePeekInvokerStore.getState().clear();
});

describe('EntityLink', () => {
  it('@SHL-FR-20 is an anchor whose href is the /r/ URL of the ref', async () => {
    await render();
    expect(screen.getByRole('link', { name: 'Open T-205' })).toHaveAttribute('href', '/r/T-205');
    expect(screen.getByRole('link', { name: 'Run 42' })).toHaveAttribute('href', '/r/L-3/run-42');
    expect(screen.getByRole('link', { name: 'Customer' })).toHaveAttribute(
      'href',
      '/r/stripe:acme:cus_123',
    );
  });

  it('@SHL-FR-20 a plain click prevents the navigation and opens the peek with the link as invoker', async () => {
    const user = userEvent.setup();
    const { router } = await render();
    const link = screen.getByRole('link', { name: 'Open T-205' });
    expect(router.history.length).toBe(1);
    await user.click(link);
    await waitFor(() => {
      expect(peek(router)).toBe('T-205');
    });
    expect(router.state.location.pathname).toBe('/');
    expect(router.history.length).toBe(2);
    expect(router.state.location.state.peekPushed).toBe(true);
    expect(usePeekInvokerStore.getState().invoker).toBe(link);
  });

  it('@SHL-FR-20 Enter on a focused link opens the peek', async () => {
    const user = userEvent.setup();
    const { router } = await render();
    screen.getByRole('link', { name: 'Open T-205' }).focus();
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(peek(router)).toBe('T-205');
    });
  });

  it.each([
    ['Meta (Cmd) click', { metaKey: true }],
    ['Ctrl click', { ctrlKey: true }],
    ['Alt click', { altKey: true }],
    ['middle click', { button: 1 }],
  ])('@SHL-FR-20 %s is left to the browser: not prevented, no peek', async (_name, init) => {
    const { router } = await render();
    const link = screen.getByRole('link', { name: 'Open T-205' });
    // The click is cancelled by the test, as the browser would leave the page; assert it was not
    // cancelled before that by checking the event's own flag from a capture listener.
    let prevented: boolean | undefined;
    document.addEventListener(
      'click',
      (event) => {
        prevented = event.defaultPrevented;
        event.preventDefault();
      },
      { once: true },
    );
    fireEvent.click(link, init);
    expect(prevented).toBe(false);
    expect(peek(router)).toBeUndefined();
    expect(router.history.length).toBe(1);
  });

  it('@SHL-FR-20 Shift-click navigates to the full page instead of the peek', async () => {
    const user = userEvent.setup();
    const { router } = await render();
    await user.keyboard('{Shift>}');
    await user.click(screen.getByRole('link', { name: 'Open T-205' }));
    await user.keyboard('{/Shift}');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/tasks/T-205');
    });
    expect(router.state.location.search).not.toHaveProperty('peek');
  });

  it('@SHL-FR-20 Shift-click on a fragment-anchored ref keeps the fragment as the hash', async () => {
    const user = userEvent.setup();
    const { router } = await render();
    await user.keyboard('{Shift>}');
    await user.click(screen.getByRole('link', { name: 'Task fragment' }));
    await user.keyboard('{/Shift}');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/tasks/T-205');
    });
    expect(router.state.location.hash).toBe('u-311');
  });

  it('@SHL-FR-23 a click while a peek is open replaces it and keeps the first invoker', async () => {
    const user = userEvent.setup();
    const { router } = await render();
    const first = screen.getByRole('link', { name: 'Open T-205' });
    await user.click(first);
    await waitFor(() => {
      expect(peek(router)).toBe('T-205');
    });
    // The modal drawer hides the page; dispatch the click on the other link directly.
    fireEvent.click(screen.getByRole('link', { name: 'Run 42', hidden: true }));
    await waitFor(() => {
      expect(peek(router)).toBe('L-3/run-42');
    });
    expect(router.history.length).toBe(2);
    expect(usePeekInvokerStore.getState().invoker).toBe(first);
  });
});
