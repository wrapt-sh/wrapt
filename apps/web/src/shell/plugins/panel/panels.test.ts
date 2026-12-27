import { describe, expect, it } from 'vitest';
import { findPanel, panelsIn } from './panels';

const items = [
  {
    id: 'acme.scoring',
    state: 'enabled' as const,
    panels: [
      { id: 'overview', title: 'Scoring overview', url: 'https://scoring.acme.example/p/overview' },
      { id: 'rules', title: 'Rules', url: 'https://scoring.acme.example/p/rules' },
    ],
  },
  {
    id: 'acme.enrich',
    state: 'disabled' as const,
    panels: [{ id: 'q', title: 'Q', url: 'https://e.acme.example/q' }],
  },
  { id: 'tasks', state: 'enabled' as const },
  {
    id: 'acme.bad',
    state: 'enabled' as const,
    panels: [{ id: 'x', title: 'X', url: 'javascript:alert(1)' }],
  },
];

describe('panelsIn', () => {
  it('lists the panels of enabled plugins in answer order', () => {
    expect(panelsIn(items)).toEqual([
      {
        plugin: 'acme.scoring',
        id: 'overview',
        title: 'Scoring overview',
        url: 'https://scoring.acme.example/p/overview',
      },
      {
        plugin: 'acme.scoring',
        id: 'rules',
        title: 'Rules',
        url: 'https://scoring.acme.example/p/rules',
      },
    ]);
  });

  it('drops a panel whose address is not http or https', () => {
    expect(panelsIn(items).map((p) => p.plugin)).not.toContain('acme.bad');
  });

  it('is empty before the first answer', () => {
    expect(panelsIn(undefined)).toEqual([]);
  });
});

describe('findPanel', () => {
  it('finds a panel by plugin and id', () => {
    expect(findPanel(panelsIn(items), 'acme.scoring', 'rules')?.title).toBe('Rules');
  });

  it('finds nothing for a disabled plugin, an unknown panel or an unknown plugin', () => {
    const panels = panelsIn(items);
    expect(findPanel(panels, 'acme.enrich', 'q')).toBeUndefined();
    expect(findPanel(panels, 'acme.scoring', 'nope')).toBeUndefined();
    expect(findPanel(panels, 'ghost', 'overview')).toBeUndefined();
  });
});
