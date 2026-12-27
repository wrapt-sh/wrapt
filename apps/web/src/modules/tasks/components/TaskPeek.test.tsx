import { render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import type { ReactNode } from 'react';
import TaskPeek from './TaskPeek';

vi.mock('@tanstack/react-router', () => ({
  Link: ({ children, params }: { children: ReactNode; params: { key: string } }) => (
    <a href={`/tasks/${params.key}`}>{children}</a>
  ),
}));
vi.mock('./TaskPanel', () => ({
  TaskPanel: ({ taskKey, compact }: { taskKey: string; compact: boolean }) => (
    <div data-compact={compact}>Panel {taskKey}</div>
  ),
}));

describe('TaskPeek (C1)', () => {
  it('shares the compact panel without duplicating the shell full-page action', () => {
    render(<TaskPeek refId="T-1" />);
    expect(screen.getByText('Panel T-1')).toHaveAttribute('data-compact', 'true');
    expect(screen.queryByRole('link', { name: 'Open full page' })).toBeNull();
  });
});
