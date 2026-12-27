import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it } from 'vitest';
import { resetMockPlugins, setMockPluginState } from '@/mocks/plugins';
import { open, setupThreadsWorld } from './harness';

/*
 * Threads draws no word about Notes or Meetings while they are not enabled (PL7 Notes, T6): the
 * composer's placeholder and the reference picker name only the sources that exist.
 */
setupThreadsWorld();
afterEach(resetMockPlugins);

const composer = () => screen.findByRole('textbox', { name: 'Message for a new thread' });

describe('the new-thread composer', () => {
  it('says meetings while Meetings is enabled', async () => {
    await open('/threads');
    expect(await composer()).toHaveAttribute(
      'placeholder',
      'Ask anything. [[ to mention a task, note, meeting or company',
    );
  });

  it('leaves meetings out while Meetings is not enabled', async () => {
    setMockPluginState('meetings', 'disabled');
    await open('/threads');
    const box = await composer();
    await expect
      .poll(() => box.getAttribute('placeholder'))
      .toBe('Ask anything. [[ to mention a task, note, or company');
  });
});

describe('the reference picker of the Info panel', () => {
  const picker = async () => {
    await open('/threads/TH-2?info=1');
    const heading = await screen.findByRole('heading', { name: 'Context' });
    const refs = within(heading.closest('section') as HTMLElement);
    await userEvent.setup().click(refs.getByRole('button', { name: 'Add context' }));
    return refs.getByRole('combobox', { name: 'Search for a reference' });
  };

  it('offers notes while Notes is enabled', async () => {
    expect(await picker()).toHaveAttribute('placeholder', 'Search tasks, notes, meetings…');
  });

  it('does not offer notes while Notes is not enabled', async () => {
    setMockPluginState('notes', 'disabled');
    const box = await picker();
    await expect.poll(() => box.getAttribute('placeholder')).toBe('Search tasks, meetings…');
  });
});
