import { screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { okPanels, pluginAvailabilityApi, type Answer } from '@/test/plugin-availability';
import { renderApp } from '@/test/render-app';

const PANEL = {
  id: 'overview',
  title: 'Scoring overview',
  url: 'https://scoring.acme.example/panels/overview',
};
const AVAILABILITY = '/api/v1/plugins/availability';
const moduleNav = () => screen.getByRole('navigation', { name: 'Modules' });

function mount(path: string, answer: Answer, role: 'member' | 'admin' = 'member') {
  const stub = pluginAvailabilityApi({ current: answer });
  const services = createFixtureServices({ role, api: stub.api });
  return { ...stub, rendered: renderApp(path, { services }) };
}

/** The plugin requests only: the shell makes its own unrelated calls (inbox counts and items). */
const paths = (request: { mock: { calls: unknown[][] } }) =>
  request.mock.calls
    .map((call) => String(call[1]))
    .filter((path) => path.startsWith('/api/v1/plugins'));

describe('the plugin panel route', () => {
  it('shows the panel of an enabled service plugin from the availability data', async () => {
    const { rendered, request } = mount(
      '/plugins/acme.scoring/panels/overview',
      okPanels({ 'acme.scoring': 'enabled' }, { 'acme.scoring': [PANEL] }),
    );
    await rendered;
    const frame = await screen.findByTitle('Scoring overview');
    expect(frame).toHaveAttribute('src', PANEL.url);
    expect(frame).toHaveAttribute('sandbox', 'allow-scripts');
    expect(screen.getByText('Hosted by scoring.acme.example · sandboxed')).toBeInTheDocument();
    expect(screen.getByRole('heading', { level: 2, name: 'Scoring overview' })).toBeVisible();
    // The page reads the shell's availability answer: no request of its own.
    expect(new Set(paths(request))).toEqual(new Set([AVAILABILITY]));
  });

  it('shows "not available" for a plugin that is switched off', async () => {
    const { rendered } = mount(
      '/plugins/acme.scoring/panels/overview',
      okPanels({ 'acme.scoring': 'disabled' }, {}),
    );
    await rendered;
    expect(
      await screen.findByRole('heading', { name: 'Plugin panel is not available' }),
    ).toBeInTheDocument();
    expect(screen.queryByTitle('Scoring overview')).toBeNull();
  });

  it('shows "not available" for a panel the plugin does not have', async () => {
    const { rendered } = mount(
      '/plugins/acme.scoring/panels/missing',
      okPanels({ 'acme.scoring': 'enabled' }, { 'acme.scoring': [PANEL] }),
    );
    await rendered;
    expect(
      await screen.findByRole('heading', { name: 'Plugin panel is not available' }),
    ).toBeInTheDocument();
  });

  it('shows "not available" for a plugin the server does not list', async () => {
    const { rendered } = mount('/plugins/unknown/panels/overview', okPanels({}, {}));
    await rendered;
    expect(
      await screen.findByRole('heading', { name: 'Plugin panel is not available' }),
    ).toBeInTheDocument();
  });
});

describe('panels in the module rail', () => {
  it('adds a link for each enabled panel after the modules, from the same request', async () => {
    const { rendered, request } = mount(
      '/',
      okPanels({ 'acme.scoring': 'enabled' }, { 'acme.scoring': [PANEL] }),
    );
    await rendered;
    const link = await within(moduleNav()).findByRole('link', { name: 'Scoring overview' });
    expect(link).toHaveAttribute('href', '/plugins/acme.scoring/panels/overview');
    const links = within(moduleNav()).getAllByRole('link');
    expect(links[links.length - 1]).toBe(link);
    expect(new Set(paths(request))).toEqual(new Set([AVAILABILITY]));
  });

  it('marks the open panel as current', async () => {
    const { rendered } = mount(
      '/plugins/acme.scoring/panels/overview',
      okPanels({ 'acme.scoring': 'enabled' }, { 'acme.scoring': [PANEL] }),
    );
    await rendered;
    const link = await within(moduleNav()).findByRole('link', { name: 'Scoring overview' });
    await waitFor(() => {
      expect(link).toHaveAttribute('aria-current', 'page');
    });
  });

  it('adds nothing for a plugin that is not enabled', async () => {
    const { rendered, request } = mount(
      '/',
      okPanels({ 'acme.scoring': 'disabled' }, { 'acme.scoring': [PANEL] }),
    );
    await rendered;
    await waitFor(() => {
      expect(request).toHaveBeenCalled();
    });
    expect(within(moduleNav()).queryByRole('link', { name: 'Scoring overview' })).toBeNull();
  });
});
