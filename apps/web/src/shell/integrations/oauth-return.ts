import { useNavigate, useSearch } from '@tanstack/react-router';
import { useEffect, useRef } from 'react';
import { invalidateQueries } from '@/data/bound-queries';
import { notify } from '@/data/notify';
import type { PlatformApi } from '@/data/api';
import type { CatalogEntry } from './api';
import { reasonMessage } from './format';
import { connectionsQuery } from './queries';

/** The toast of a successful return; `email` says how the Gmail sending part of it went. */
export function connectedToast(
  name: string,
  email: string | undefined,
): { title: string; description?: string } {
  if (email === 'enabled')
    return {
      title: 'Email enabled',
      description: 'Wrapt can send email you write. It cannot read your mail.',
    };
  if (email === 'declined')
    return {
      title: `${name} connected`,
      description: 'Email was not enabled. You can turn it on later.',
    };
  return { title: `${name} connected` };
}

/**
 * The OAuth return (plan D5): the API sends the browser back with `oauth`, `reason`, `provider` and
 * `connection`. Shows one toast, refreshes the connections and removes the four params (replace).
 * Waits for the catalog so the toast can name the provider.
 */
export function useOAuthReturn(api: PlatformApi, catalog: readonly CatalogEntry[] | undefined) {
  const search: { oauth?: string; reason?: string; provider?: string; email?: string } = useSearch({
    strict: false,
  });
  const navigate = useNavigate();
  const handled = useRef(false);
  const { oauth, reason, provider, email } = search;

  useEffect(() => {
    if ((oauth !== 'connected' && oauth !== 'failed') || catalog === undefined || handled.current)
      return;
    handled.current = true;
    const name = catalog.find((c) => c.id === provider)?.name ?? provider ?? 'The provider';
    if (oauth === 'connected') {
      notify(connectedToast(name, email));
      void invalidateQueries({ queryKey: connectionsQuery(api).queryKey });
    } else {
      notify({ title: reasonMessage(reason, name, `${name} sign-in failed. Try again.`) });
    }
    void navigate({
      to: '.',
      replace: true,
      search: (prev: Record<string, unknown>) => ({
        ...prev,
        oauth: undefined,
        reason: undefined,
        provider: undefined,
        connection: undefined,
        email: undefined,
      }),
    });
  }, [oauth, reason, provider, email, catalog, api, navigate]);

  useEffect(() => {
    if (oauth === undefined) handled.current = false;
  }, [oauth]);
}
