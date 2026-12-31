import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ReactNode } from 'react';
import { describe, expect, it } from 'vitest';
import { entryOf } from '@/test/fixtures/run-time-plugins';
import { createFixtureServices } from '@/test/fixtures/services';
import { iconFor, setModuleIcons } from '@/shell/frame/icons';
import { FilterBar } from '@/shell/inbox/FilterBar';
import { defaultFilters, filtersFromSearch } from '@/shell/inbox/filters';
import { moduleWords } from '@/shell/projects/admin/labels';
import { reservedAddresses } from '@/shell/projects/admin/validate';
import { createModuleRegistry } from '@/shell/registry';
import { inboxSearchSchema } from '@/shell/routes/search-params';
import type { ModuleManifest } from '@/shell/sdk';
import { withShell } from '@/test/with-shell';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';

/** The core has lists of the modules it knows. A module that is in none of them has to work. */
const Mark = () => <svg data-testid="own-icon" />;
const [module] = entryOf('counters', {
  id: 'ct-board',
  label: 'Counters',
  description: 'Numbers that people count',
  icon: 'abacus',
  Icon: Mark,
}).modules as [ModuleManifest];
const services = { ...createFixtureServices(), registry: createModuleRegistry([module]) };

const bar = withShell({ services })(
  () => (
    <FilterBar
      filters={defaultFilters()}
      tab="all"
      count={0}
      onChange={() => undefined}
      onApply={() => undefined}
    />
  ),
  {} as never,
);

describe('a module that the core has never heard of', () => {
  it('has its own name and line on the Modules tab', () => {
    expect(moduleWords('ct-board', [module])).toEqual({
      label: 'Counters',
      description: 'Numbers that people count',
    });
    expect(moduleWords('ct-board', [])).toEqual({ label: 'ct-board', description: '' });
    // A module of the core's own list keeps the words of the list.
    expect(moduleWords('threads', [{ ...module, id: 'threads' }]).label).toBe('Threads');
  });

  it('is offered by the module filter of the Inbox and stays in its address', async () => {
    const user = userEvent.setup();
    render(
      <QueryClientProvider client={new QueryClient()}>{bar as ReactNode}</QueryClientProvider>,
    );
    await user.click(await screen.findByRole('button', { name: 'Module' }));
    expect(await screen.findByRole('menuitemcheckbox', { name: 'Counters' })).toBeVisible();
    const search = inboxSearchSchema.parse({ module: 'ct-board,threads,Bad!' });
    expect(search.module).toBe('ct-board,threads');
    expect(filtersFromSearch(search).modules).toEqual(['ct-board', 'threads']);
  });

  it('keeps its address from being the address of a project', () => {
    expect(reservedAddresses([module.basePath]).has('counters')).toBe(true);
  });

  it('brings its own icon, and cannot take one of the app', () => {
    setModuleIcons([module, { ...module, icon: 'home' }]);
    const Icon = iconFor('abacus');
    render(Icon ? <Icon /> : null);
    expect(screen.getByTestId('own-icon')).toBeInTheDocument();
    expect(iconFor('home')).not.toBe(Mark);
    setModuleIcons([]);
  });
});
