import { screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderLinks } from '@/test/render-links';
import { refPlugin } from '../plugins/ref-plugins';
import { EntityLink } from './EntityLink';

const mocks = vi.hoisted(() => ({ mail: true }));

// The install state of Mail (PL7): the leaf hook answers from the test.
vi.mock('../plugins/use-plugin-enabled', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../plugins/use-plugin-enabled')>()),
  usePluginEnabled: (plugin: string) => (plugin === 'mail' ? mocks.mail : true),
}));

beforeEach(() => {
  mocks.mail = true;
});

function Page() {
  return (
    <div>
      <EntityLink refId="MD-3">Follow-up to Ravi</EntityLink>
      <EntityLink refId="T-205">Open T-205</EntityLink>
    </div>
  );
}

describe('MD references with Mail off (PL7)', () => {
  it('names mail as the plugin of an MD ref', () => {
    expect(refPlugin('MD-3')).toBe('mail');
    expect(refPlugin('T-205')).toBeUndefined();
  });

  it('shows a mail message as plain text while the plugin is not enabled', async () => {
    mocks.mail = false;
    await renderLinks(Page, { services: createFixtureServices({ role: 'admin' }) });
    expect(screen.getByText('Follow-up to Ravi')).toBeInTheDocument();
    expect(screen.queryByRole('link', { name: 'Follow-up to Ravi' })).toBeNull();
    // Other refs are untouched.
    expect(screen.getByRole('link', { name: 'Open T-205' })).toHaveAttribute('href', '/r/T-205');
  });
});
