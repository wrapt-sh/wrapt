import type { NavItem, NavItemId } from '@/shell/nav/model';
import type { SlotComponent } from '@/shell/sdk/manifest';

/** One entry of the phone's tab bar or More sheet. */
export interface PhoneEntry {
  id: NavItemId | 'inbox';
  label: string;
  icon: string;
  to: string;
  Indicator?: SlotComponent | undefined;
  /** Whether this is the current page, as the navigation model decides. */
  current: boolean;
}

export interface PhoneModel {
  /** Home, Inbox, Tasks, Threads: those present, in this order. */
  tabs: readonly PhoneEntry[];
  /** Every other top item, in the model's order. */
  more: readonly PhoneEntry[];
  /** The current page is a module of the More sheet: the More tab is highlighted. */
  moreCurrent: boolean;
}

/** The tabs of the bar, in order (ADR-0116); Inbox is the shell's own and is always present. */
const TAB_IDS: readonly (NavItemId | 'inbox')[] = ['home', 'inbox', 'tasks', 'threads'];

/**
 * Splits the navigation model's top items for the phone (OS3e): the four tabs and the rest for
 * the More sheet. Pure and order-preserving; a module missing from `top` (off in the project,
 * gated) has no tab and no tile. `active` is the id of the current top item, `'inbox'` on the
 * Inbox, or undefined on a shell route.
 */
export function phoneTabs(
  top: readonly NavItem[],
  active: NavItemId | 'inbox' | undefined,
): PhoneModel {
  const entry = (item: NavItem): PhoneEntry => ({
    id: item.id,
    label: item.label,
    icon: item.icon,
    to: item.to,
    Indicator: item.Indicator,
    current: active === item.id,
  });
  const inbox: PhoneEntry = {
    id: 'inbox',
    label: 'Inbox',
    icon: 'inbox',
    to: '/inbox',
    current: active === 'inbox',
  };
  const byId = new Map<string, PhoneEntry>(top.map((item) => [item.id, entry(item)]));
  const tabs: PhoneEntry[] = [];
  for (const id of TAB_IDS) {
    const found = id === 'inbox' ? inbox : byId.get(id);
    if (found) tabs.push(found);
  }
  const more = top.filter((item) => !TAB_IDS.includes(item.id)).map(entry);
  return { tabs, more, moreCurrent: more.some((item) => item.current) };
}
