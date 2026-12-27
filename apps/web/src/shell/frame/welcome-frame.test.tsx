import { act, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { notify } from '@/data/notify';
import { createOnboardingGate } from '@/shell/onboarding/state';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';

const pending = () => ({
  ...createFixtureServices({ role: 'member' }),
  onboarding: createOnboardingGate('pending'),
});

describe('the frame on /welcome (mockup body.ob-full)', () => {
  it('has no module rail, module navigation, view bar or palette', async () => {
    await renderApp('/welcome', { services: pending() });
    expect(screen.queryByRole('banner')).toBeNull();
    expect(screen.queryByRole('navigation')).toBeNull();
    expect(screen.queryByRole('link', { name: /Inbox/ })).toBeNull();
    expect(document.querySelector('[data-view-heading]')).toBeNull();
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('has no shortcuts: the palette does not open on ⌘K or Ctrl+K', async () => {
    const user = userEvent.setup();
    await renderApp('/welcome', { services: pending() });
    await user.keyboard('{Meta>}k{/Meta}');
    await user.keyboard('{Control>}k{/Control}');
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(screen.queryByRole('combobox')).toBeNull();
  });

  it('keeps the skip link, which focuses <main id="main">', async () => {
    const user = userEvent.setup();
    await renderApp('/welcome', { services: pending() });
    const main = screen.getByRole('main');
    expect(main).toHaveAttribute('id', 'main');
    const skip = screen.getByRole('link', { name: 'Skip to content' });
    expect(skip).toHaveAttribute('href', '#main');
    await user.click(skip);
    expect(main).toHaveFocus();
  });

  it('keeps the announcer region and the toaster', async () => {
    await renderApp('/welcome', { services: pending() });
    expect(document.querySelector('[role="status"][aria-live="polite"]')).not.toBeNull();
    act(() => {
      notify({ title: 'Acme connected' });
    });
    expect(await screen.findByText('Acme connected')).toBeInTheDocument();
  });

  it('sets the document title from the route', async () => {
    await renderApp('/welcome', { services: pending() });
    await screen.findByRole('main');
    expect(document.title).toBe('Welcome · Wrapt');
  });

  it('leaves the other frames alone: a done person has the module rail everywhere', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'member' }) });
    expect(within(screen.getByRole('banner')).getByText('Wrapt')).toBeInTheDocument();
  });
});
