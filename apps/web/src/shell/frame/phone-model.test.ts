import { describe, expect, it } from 'vitest';
import type { NavItem } from '@/shell/nav/model';
import { phoneTabs } from './phone-model';

const item = (id: string, label = id): NavItem => ({
  id,
  label,
  icon: id,
  to: id === 'home' ? '/' : `/${id}`,
});
const TOP = ['home', 'threads', 'loops', 'tasks', 'meetings', 'notes', 'crm'].map((id) => item(id));
const ids = (entries: readonly { id: string }[]) => entries.map((e) => e.id);

describe('phoneTabs: the tab bar and the More sheet @SHL-FR-01', () => {
  it('has Home, Inbox, Tasks, Threads in that order', () => {
    expect(ids(phoneTabs(TOP, 'home').tabs)).toEqual(['home', 'inbox', 'tasks', 'threads']);
  });

  it('drops the tab of a module missing from the nav model; Inbox always stays', () => {
    const top = TOP.filter((i) => i.id !== 'tasks' && i.id !== 'home');
    expect(ids(phoneTabs(top, undefined).tabs)).toEqual(['inbox', 'threads']);
  });

  it('puts every other module into More, in the model order', () => {
    const model = phoneTabs(TOP, 'home');
    expect(ids(model.more)).toEqual(['loops', 'meetings', 'notes', 'crm']);
  });

  it('keeps the active module current in its tab and does not highlight More', () => {
    const model = phoneTabs(TOP, 'tasks');
    expect(model.tabs.filter((t) => t.current).map((t) => t.id)).toEqual(['tasks']);
    expect(model.moreCurrent).toBe(false);
  });

  it('marks the Inbox tab current on the inbox', () => {
    const model = phoneTabs(TOP, 'inbox');
    expect(model.tabs.filter((t) => t.current).map((t) => t.id)).toEqual(['inbox']);
    expect(model.tabs.find((t) => t.id === 'inbox')?.to).toBe('/inbox');
  });

  it('keeps the current flag on a More module and highlights the More tab', () => {
    const model = phoneTabs(TOP, 'notes');
    expect(model.more.find((m) => m.id === 'notes')?.current).toBe(true);
    expect(model.more.filter((m) => m.current)).toHaveLength(1);
    expect(model.tabs.some((t) => t.current)).toBe(false);
    expect(model.moreCurrent).toBe(true);
  });

  it('highlights nothing on a shell route', () => {
    const model = phoneTabs(TOP, undefined);
    expect(model.moreCurrent).toBe(false);
    expect(model.tabs.some((t) => t.current)).toBe(false);
  });
});
