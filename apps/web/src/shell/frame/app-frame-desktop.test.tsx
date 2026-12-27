import { screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';

describe('the frame without a phone match keeps the desktop rail @SHL-FR-01', () => {
  it('renders the module rail and no Primary tab bar', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    expect(screen.getByRole('navigation', { name: 'Modules' })).toBeVisible();
    expect(screen.queryByRole('navigation', { name: 'Primary' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'More' })).toBeNull();
  });
});
