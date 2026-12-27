import { screen, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderLinks } from '@/test/render-links';
import { EntityChip } from './EntityChip';

const chipLink = () => within(screen.getByRole('main')).getByRole('link');

function chip(props: Parameters<typeof EntityChip>[0]) {
  return renderLinks(() => <EntityChip {...props} />, {
    services: createFixtureServices({ role: 'admin' }),
  });
}

describe('EntityChip text per state (SHL-FR-21)', () => {
  it('shows the key and the title for an active entity', async () => {
    await chip({ refId: 'T-205', title: 'Comment sorting', state: 'active' });
    const link = chipLink();
    expect(link).toHaveTextContent('T-205 Comment sorting');
    expect(link).toHaveAttribute('href', '/r/T-205');
  });

  it('defaults to active and shows only the key without a title', async () => {
    await chip({ refId: 'T-205' });
    expect(chipLink()).toHaveTextContent(/^T-205$/);
  });

  it('shows "C-41 · no access" for a restricted entity, never a title', async () => {
    await chip({ refId: 'C-41', title: 'Kestrel Robotics', state: 'restricted' });
    const link = chipLink();
    expect(link).toHaveTextContent('C-41 · no access');
    expect(link).not.toHaveTextContent('Kestrel');
  });

  it('shows "T-12 · deleted" for a deleted entity, never a title', async () => {
    await chip({ refId: 'T-12', title: 'Old title', state: 'deleted' });
    const link = chipLink();
    expect(link).toHaveTextContent('T-12 · deleted');
    expect(link).not.toHaveTextContent('Old title');
  });

  it('shows "Not found" for an unavailable entity and does not echo the ref', async () => {
    await chip({ refId: 'ZZ-9', state: 'unavailable' });
    const link = chipLink();
    expect(link).toHaveTextContent(/^Not found$/);
  });

  it('marks an archived entity', async () => {
    await chip({ refId: 'T-205', title: 'Comment sorting', state: 'archived' });
    expect(chipLink()).toHaveTextContent('T-205 Comment sorting archived');
  });

  it('renders an icon before the text', async () => {
    await chip({ refId: 'T-205', icon: <svg data-testid="icon" aria-hidden="true" /> });
    expect(screen.getByTestId('icon')).toBeInTheDocument();
  });
});
