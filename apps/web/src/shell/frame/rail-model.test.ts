import { describe, expect, it } from 'vitest';
import { CORE_TOP } from '@/shell/nav.config';
import type { NavItem } from '@/shell/nav/model';
import { railModel } from './rail-model';

const item = (id: string, label = id): NavItem => ({
  id,
  label,
  icon: id,
  to: id === 'home' ? '/' : `/${id}`,
});
const ids = (items: readonly NavItem[]) => items.map((i) => i.id);

describe('railModel: core modules, separator, other modules @SHL-FR-01', () => {
  it('splits the top items into the core ones and the others, each in the given order', () => {
    const top = ['home', 'threads', 'loops', 'tasks', 'meetings', 'notes'].map((id) => item(id));
    const model = railModel(top);
    expect(ids(model.core)).toEqual(['home', 'threads', 'loops']);
    expect(ids(model.others)).toEqual(['tasks', 'meetings', 'notes']);
    expect(model.separator).toBe(true);
  });

  it('preserves the order of the model: it never re-sorts', () => {
    const top = ['home', 'notes', 'threads', 'tasks', 'loops'].map((id) => item(id));
    const model = railModel(top);
    expect(ids(model.core)).toEqual(['home', 'threads', 'loops']);
    expect(ids(model.others)).toEqual(['notes', 'tasks']);
  });

  it('has no separator when only core modules remain', () => {
    const model = railModel([item('home'), item('threads'), item('loops')]);
    expect(ids(model.others)).toEqual([]);
    expect(model.separator).toBe(false);
  });

  it('has no separator when only Home and Loops-as-a-tab are left (Threads is the only core module)', () => {
    const model = railModel([item('home'), item('threads')]);
    expect(ids(model.core)).toEqual(['home', 'threads']);
    expect(model.separator).toBe(false);
  });

  it('draws the separator after the last core item that is present', () => {
    // Threads is off in the project: Home is the only core item, and the rest follows it.
    const model = railModel([item('home'), item('loops'), item('tasks')]);
    expect(ids(model.core)).toEqual(['home', 'loops']);
    expect(ids(model.others)).toEqual(['tasks']);
    expect(model.separator).toBe(true);
  });

  it('has no separator when no core module is present, only others', () => {
    const model = railModel([item('tasks'), item('crm')]);
    expect(model.core).toEqual([]);
    expect(ids(model.others)).toEqual(['tasks', 'crm']);
    expect(model.separator).toBe(false);
  });

  it('is empty for an empty menu', () => {
    expect(railModel([])).toEqual({ core: [], others: [], separator: false });
  });

  it('takes the core ids from nav.config (CORE_TOP)', () => {
    expect([...CORE_TOP]).toEqual(['home', 'threads', 'loops']);
  });
});
