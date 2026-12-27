import type { AdminUser } from '@wrapt/api-client/platform';
import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { OnboardingCell } from './OnboardingCell';
import type { UserRow } from './rows';

function pending(stepsDone: number | null, stepsTotal: number | null): UserRow {
  const user: AdminUser = {
    id: 'u1',
    email: 'priya@wrapt.example',
    handle: '@priya',
    display_name: 'Priya Rao',
    avatar_url: null,
    role: 'member',
    status: 'active',
    last_login_at: null,
    invited_by: null,
    onboarding: {
      state: 'pending',
      onboarded_at: null,
      steps_done: stepsDone,
      steps_total: stepsTotal,
      needs_attention: false,
    },
  };
  return { kind: 'user', key: 'u-u1', user };
}

describe('OnboardingCell (pending person)', () => {
  it('counts the step against the server total', () => {
    render(<OnboardingCell row={pending(1, 3)} />);
    expect(screen.getByText('Onboarding: step 2 of 3')).toBeVisible();
  });

  it('never goes past the total', () => {
    render(<OnboardingCell row={pending(2, 2)} />);
    expect(screen.getByText('Onboarding: step 2 of 2')).toBeVisible();
  });

  it('shows plain Onboarding when no step is required', () => {
    render(<OnboardingCell row={pending(0, 0)} />);
    expect(screen.getByText('Onboarding')).toBeVisible();
  });

  it('shows plain Onboarding when the total is missing', () => {
    render(<OnboardingCell row={pending(null, null)} />);
    expect(screen.getByText('Onboarding')).toBeVisible();
  });
});
