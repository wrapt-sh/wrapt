import { render, screen } from '@testing-library/react';
import { createElement } from 'react';
import { describe, expect, it } from 'vitest';
import type { ModuleManifest } from '@/shell/sdk';
import tasks from './manifest';

const manifest: ModuleManifest = tasks;

describe('Tasks manifest (D1, D18, D19)', () => {
  it('registers the task entity, canonical route and lazy ref surfaces', () => {
    const spec = manifest.refs?.[0];
    expect(spec).toMatchObject({ prefix: 'T', kind: 'task', collection: 'tasks' });
    expect(spec?.entityQuery('T-1').queryKey).toEqual(['tasks', 'entity', 'T-1']);
    expect(spec?.route('T-1', { type: 'key', prefix: 'T', number: 1 })).toEqual({
      to: '/tasks/$key',
      params: { key: 'T-1' },
    });
    for (const component of [spec?.HoverCard, spec?.Peek, manifest.search?.task])
      expect(component).toMatchObject({ $$typeof: Symbol.for('react.lazy') });
    expect(manifest.gate).toEqual({ feature: 'tasks.enabled' });
  });

  it.each([
    ['suggested', 'Suggested'],
    ['backlog', 'Backlog'],
    ['todo', 'To do'],
    ['in_progress', 'In progress'],
    ['in_review', 'In review'],
    ['done', 'Done'],
    ['canceled', 'Canceled'],
    [null, 'To do'],
  ])('labels the %s chip glyph as %s', (status, label) => {
    const ChipIcon = manifest.refs?.[0]?.ChipIcon;
    if (!ChipIcon) throw new Error('Missing task chip glyph');
    render(createElement(ChipIcon, { status }));
    expect(screen.getByRole('img', { name: label })).toHaveAttribute('data-slot', 'status-glyph');
  });

  it('offers the three task commands', () => {
    expect(
      manifest.commands?.({
        route: '/',
        refsInView: [],
        selection: [],
        user: { id: 'viewer', role: 'member' },
      }),
    ).toEqual([
      expect.objectContaining({ title: 'New task', href: '/tasks?new=1' }),
      expect.objectContaining({ title: 'My tasks', href: '/tasks?owner=me' }),
      expect.objectContaining({
        title: 'Suggested tasks',
        href: '/tasks?builtin=suggested&view=list',
      }),
    ]);
  });
});
