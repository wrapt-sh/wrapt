import { useNavigate, useRouterState } from '@tanstack/react-router';
import { useEffect } from 'react';
import { createListContextStore, useListContext, type ListContextLayout } from '@/shell/sdk';
import { isDealRef } from './useCompanyDrawer';

/**
 * The list a company or deal page was opened from (the pipeline or the Companies list): the shell's
 * list context under the `crm` namespace. A snapshot holds the keys the list opens a card or row
 * with (`C-n`, or `D-n` for a closed deal), and the page finds itself by its own key or by its
 * company's.
 */
const store = createListContextStore('crm');

/** The company page scope the J/K and arrow bindings belong to (not the peek). */
export const COMPANY_PAGE_SCOPE = 'route:crm.company' as const;

/** Single keys must not fire while a button, menu, field or editor has the focus. */
const keyboardTarget = (): boolean =>
  !document.activeElement?.closest(
    'button,input,textarea,select,[contenteditable="true"],[role="menu"],[role="listbox"],[role="option"]',
  );

/** The `?ctx=` snapshot id of the current location. */
export function useCompanyContextId(): string | undefined {
  return useRouterState({
    select: (s) => {
      const ctx = (s.location.search as { ctx?: unknown }).ctx;
      return typeof ctx === 'string' ? ctx : undefined;
    },
  });
}

/**
 * Opens `key`'s page (a deal key opens its company with that deal selected), with the snapshot
 * `ctx`; `replace` swaps the current history entry.
 */
function useOpenPage() {
  const navigate = useNavigate();
  return (key: string, ctx: string | undefined, replace = false): void => {
    const search = ctx ? { search: { ctx } } : {};
    if (isDealRef(key)) {
      void navigate({ to: '/crm/deals/$key', params: { key }, replace, ...search });
    } else {
      void navigate({ to: '/crm/companies/$key', params: { key }, replace, ...search });
    }
  };
}

/**
 * Position and previous/next for the open page in the list it came from, and `J`/`K`/arrows on the
 * page scope. `keys` are the page's own spellings (its route key, and its company's key).
 */
export function useCompanyContext(keys: readonly string[], ctxId: string | undefined) {
  const openPage = useOpenPage();
  return useListContext({
    store,
    keys,
    ctxId,
    goTo: (key, id) => {
      openPage(key, id);
    },
    scope: COMPANY_PAGE_SCOPE,
    idPrefix: 'crm',
    group: 'CRM',
    noun: 'company',
    canBind: keyboardTarget,
  });
}

/**
 * Saves the displayed key order of a list or the board and returns its id (null without storage).
 * `peekKey` also remembers it for the drawer's "Open full page", which goes through `/r/<ref>` and
 * cannot carry `?ctx=` (`useAdoptCompanyPeekContext`).
 */
export function snapshotCompanyList(
  keys: readonly string[],
  layout: ListContextLayout,
  label: string,
  peekKey?: string,
): string | null {
  const ctx = store.write({ keys: [...keys], layout, label });
  if (ctx && peekKey) store.rememberPeek(peekKey, ctx);
  return ctx;
}

/** The page: with no `?ctx=`, claim the list the drawer was opened from and put it in the URL. */
export function useAdoptCompanyPeekContext(key: string): void {
  const openPage = useOpenPage();
  const ctxId = useCompanyContextId();
  useEffect(() => {
    if (ctxId) return;
    const id = store.takePeek(key);
    if (id) openPage(key, id, true);
    // `openPage` is a new closure each render; it only reads the stable router navigate.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [ctxId, key]);
}
